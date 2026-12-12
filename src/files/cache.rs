//! Cache de escrita (write-back) de um volume. A escrita do convidado é confirmada depois de
//! registrada num arquivo pré-alocado (o log, padrão `<volume>/.elfo/cache.bin`) e guardada na
//! RAM; a gravação no arquivo de destino acontece depois, em lotes contíguos (extents
//! coalescidos), por tempo ocioso, por volume de dados pendentes, ao `fsync` e na saída.
//!
//! O log é o diário: se o loader morre antes de drenar (SIGKILL, falha), a próxima montagem do
//! volume reaplica os registros válidos nos arquivos e avisa. Isso protege contra a morte do
//! processo, não contra queda de energia (o log fica no cache do sistema, salvo com `fsync`).
//! Com `storage: ram` o log some, e a recuperação também.
//!
//! Coerência: toda operação por caminho (`resolve`) e toda leitura, `fstat`, `ftruncate`, mapeamento
//! etc. drena antes o arquivo envolvido; mapeamento de arquivo desliga o cache para ele. O cache
//! é do processo: o `fork` e o link duro drenam tudo e o desligam (limite documentado), porque
//! outro processo veria o arquivo sem os dados pendentes.

use crate::hostfs::Open as OpenOptions;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{self, Seek, SeekFrom, Write};
use std::os::windows::fs::FileExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};
use windows_sys::Win32::Foundation::{HANDLE, NTSTATUS};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

const HDR: u64 = 4096;
const MAGIC_HDR: [u8; 8] = *b"ELFOCAC1";
const REC: u32 = 0x3143_4552;
const PAD: u32 = 0x3144_4150;
const SIZE_REC: usize = 48;
const IDLE: Duration = Duration::from_millis(200);
const AGE_MAX: Duration = Duration::from_secs(1);
const MIN_CAP: u64 = 256 * 1024;

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtSetInformationFile(
        file: HANDLE,
        io: *mut IO_STATUS_BLOCK,
        info: *mut std::ffi::c_void,
        len: u32,
        class: u32,
    ) -> NTSTATUS;
}

const FILE_ALLOCATION_INFORMATION: u32 = 19;

/// Reserva os clusters do arquivo (o NTFS não deixa o espaço faltar no meio da escrita).
fn pre_allocate(f: &File, bytes: u64) -> io::Result<()> {
    let mut size = bytes as i64;
    // SAFETY: `size` é o FILE_ALLOCATION_INFORMATION (um i64) e vive durante a chamada.
    let st = unsafe {
        let mut io: IO_STATUS_BLOCK = std::mem::zeroed();
        NtSetInformationFile(
            f.as_raw_handle() as HANDLE,
            &mut io,
            (&raw mut size).cast(),
            8,
            FILE_ALLOCATION_INFORMATION,
        )
    };
    if st < 0 {
        return Err(io::Error::from_raw_os_error(
            // SAFETY: conversão pura de código.
            unsafe { windows_sys::Win32::Foundation::RtlNtStatusToDosError(st) } as i32,
        ));
    }
    f.set_len(bytes)
}

/// Parâmetros do cache de um volume.
pub struct Config {
    pub bytes: u64,
    pub ram: bool,
    pub path: Option<PathBuf>,
}

enum Log {
    CacheFile(File),
    Ram,
}

/// Outro objeto de arquivo para o mesmo arquivo: a posição é própria. Com a cópia do handle
/// (`try_clone`) a posição seria dividida, e a gravação em lote (que a mexe no Windows) deslocaria
/// o `read` e o `write` do convidado. O handle que só acrescenta não depende de posição.
fn reopen(f: &File, append: bool, host: &Path) -> io::Result<File> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_APPEND_DATA, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_DATA,
        ReOpenFile,
    };
    if append {
        return f.try_clone();
    }
    if crate::hostfs::remote() {
        // Dentro do AppContainer o ReOpenFile é negado: o broker abre de novo, pelo caminho.
        return OpenOptions::new()
            .write(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .open(host);
    }
    // SAFETY: o handle é válido enquanto `f` existir; o resultado é um handle novo, só nosso.
    let h = unsafe {
        ReOpenFile(
            f.as_raw_handle(),
            FILE_WRITE_DATA | FILE_APPEND_DATA,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            0,
        )
    };
    if h as isize == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: handle recém-criado que ninguém mais tem.
    Ok(File::from(unsafe { OwnedHandle::from_raw_handle(h) }))
}

/// Dados pendentes de um arquivo do host.
struct CacheFile {
    h: File,
    /// O handle só acrescenta (O_APPEND): os dados são sempre contíguos no fim.
    append: bool,
    /// Fim lógico do arquivo, contando o que ainda não foi gravado.
    eof: u64,
    ext: BTreeMap<u64, Vec<u8>>,
}

struct State {
    log: Log,
    cap: u64,
    epoch: u64,
    head: u64,
    tail: u64,
    limit: u64,
    pending: u64,
    files: HashMap<String, CacheFile>,
    bypass: HashSet<String>,
    first: Option<Instant>,
    last: Instant,
    error: Option<i32>,
}

pub struct Cache {
    /// Pasta do volume.
    root: PathBuf,
    /// Nome (no volume) a esconder da listagem: a pasta do log padrão.
    hidden: Option<String>,
    state: Mutex<State>,
    disabled: AtomicBool,
}

static CACHES: OnceLock<Vec<Arc<Cache>>> = OnceLock::new();
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Algum cache está ligado neste processo? (barato; guarda o caminho comum)
pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// Registra os caches dos volumes da execução (uma vez por processo).
pub fn register(caches: Vec<Arc<Cache>>) {
    if !caches.is_empty() && CACHES.set(caches).is_ok() {
        ACTIVE.store(true, Ordering::SeqCst);
    }
}

fn key(p: &Path) -> String {
    p.to_string_lossy().to_lowercase()
}

fn fnv(parts: &[&[u8]]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for p in parts {
        for b in *p {
            h = (h ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    h
}

fn alinha8(n: u64) -> u64 {
    (n + 7) & !7
}

fn read_u32(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i..i + 4].try_into().expect("4 bytes"))
}

fn read_u64(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(b[i..i + 8].try_into().expect("8 bytes"))
}

fn write_in(f: &File, mut off: u64, mut b: &[u8]) -> io::Result<()> {
    while !b.is_empty() {
        let n = f.seek_write(b, off)?;
        if n == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        off += n as u64;
        b = &b[n..];
    }
    Ok(())
}

fn read_in(f: &File, mut off: u64, mut b: &mut [u8]) -> io::Result<()> {
    while !b.is_empty() {
        let n = f.seek_read(b, off)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        off += n as u64;
        b = &mut b[n..];
    }
    Ok(())
}

/// Junta `data` em `off` aos trechos já pendentes (o novo vale sobre o antigo).
fn insert(ext: &mut BTreeMap<u64, Vec<u8>>, off: u64, data: &[u8]) {
    let end = off + data.len() as u64;
    // Caso comum: continua o último trecho.
    if let Some((&k, v)) = ext.iter_mut().next_back()
        && k + v.len() as u64 == off
    {
        v.extend_from_slice(data);
        return;
    }
    let touched: Vec<u64> = ext
        .range(..=end)
        .filter(|(k, v)| **k + v.len() as u64 >= off)
        .map(|(k, _)| *k)
        .collect();
    let ini = touched.first().map_or(off, |k| (*k).min(off));
    let mut end_new = end;
    for k in &touched {
        end_new = end_new.max(k + ext[k].len() as u64);
    }
    let mut buf = vec![0u8; (end_new - ini) as usize];
    for k in &touched {
        let v = ext.remove(k).expect("trecho existe");
        buf[(k - ini) as usize..(k - ini) as usize + v.len()].copy_from_slice(&v);
    }
    buf[(off - ini) as usize..(off - ini) as usize + data.len()].copy_from_slice(data);
    ext.insert(ini, buf);
}

impl State {
    fn physical(&self, pos: u64) -> u64 {
        HDR + pos % self.cap
    }

    fn write_hdr(&self) -> io::Result<()> {
        let Log::CacheFile(f) = &self.log else {
            return Ok(());
        };
        let mut b = [0u8; 40];
        b[..8].copy_from_slice(&MAGIC_HDR);
        b[8..16].copy_from_slice(&self.cap.to_le_bytes());
        b[16..24].copy_from_slice(&self.tail.to_le_bytes());
        b[24..32].copy_from_slice(&self.epoch.to_le_bytes());
        let c = fnv(&[&b[..32]]);
        b[32..40].copy_from_slice(&c.to_le_bytes());
        write_in(f, 0, &b)
    }

    fn write_log(&self, pos: u64, b: &[u8]) -> io::Result<()> {
        match &self.log {
            Log::CacheFile(f) => write_in(f, self.physical(pos), b),
            Log::Ram => Ok(()),
        }
    }

    /// Acrescenta um registro ao log, drenando se o anel estiver cheio.
    fn register(&mut self, host: &Path, off: u64, data: &[u8]) -> io::Result<()> {
        // Sem arquivo de log não há o que registrar: o índice na RAM é tudo.
        if matches!(self.log, Log::Ram) {
            return Ok(());
        }
        let path = host.to_string_lossy();
        let total = alinha8((SIZE_REC + path.len() + data.len()) as u64);
        loop {
            let rest = self.cap - self.head % self.cap;
            let extra = if rest < total { rest } else { 0 };
            if total + extra <= self.cap - (self.head - self.tail) {
                if extra > 0 {
                    if extra >= 8 {
                        let mut p = [0u8; 8];
                        p[..4].copy_from_slice(&PAD.to_le_bytes());
                        p[4..].copy_from_slice(&(extra as u32).to_le_bytes());
                        self.write_log(self.head, &p)?;
                    }
                    self.head += extra;
                }
                break;
            }
            if self.head == self.tail {
                return Err(io::Error::from_raw_os_error(112)); // ERROR_DISK_FULL
            }
            self.drain_everything();
        }
        let mut r = Vec::with_capacity(total as usize);
        r.resize(SIZE_REC, 0);
        r[..4].copy_from_slice(&REC.to_le_bytes());
        r[4..8].copy_from_slice(&(path.len() as u32).to_le_bytes());
        r[8..12].copy_from_slice(&(data.len() as u32).to_le_bytes());
        r[16..24].copy_from_slice(&self.head.to_le_bytes());
        r[24..32].copy_from_slice(&off.to_le_bytes());
        r[32..40].copy_from_slice(&self.epoch.to_le_bytes());
        let c = fnv(&[&r[..40], path.as_bytes(), data]);
        r[40..48].copy_from_slice(&c.to_le_bytes());
        r.extend_from_slice(path.as_bytes());
        r.extend_from_slice(data);
        r.resize(total as usize, 0);
        self.write_log(self.head, &r)?;
        self.head += total;
        Ok(())
    }

    /// Grava no destino o que o arquivo tem pendente e solta o handle.
    fn drain_file(&mut self, a: CacheFile) {
        let mut fail = None;
        for (off, data) in &a.ext {
            let mut h = &a.h;
            let r = if a.append {
                h.write_all(data)
            } else {
                write_in(&a.h, *off, data)
            };
            if let Err(e) = r {
                fail = Some(e.raw_os_error().unwrap_or(5));
            }
            self.pending = self.pending.saturating_sub(data.len() as u64);
        }
        if fail.is_some() {
            self.error = fail;
        }
    }

    /// Grava tudo o que está pendente. Com isso o log inteiro já está no destino e recomeça vazio:
    /// um arquivo nunca é drenado sozinho, para que a recuperação não reaplique um registro velho
    /// por cima de uma escrita posterior.
    fn drain_everything(&mut self) {
        let files: Vec<CacheFile> = self.files.drain().map(|(_, a)| a).collect();
        for a in files {
            self.drain_file(a);
        }
        self.end_cycle();
    }

    fn end_cycle(&mut self) {
        if self.files.is_empty() && self.head != self.tail {
            self.tail = self.head;
            let _ = self.write_hdr();
        }
        if self.files.is_empty() {
            self.pending = 0;
            self.first = None;
        }
    }
}

impl Cache {
    /// Abre (e recupera) o cache de um volume. `thread` liga a thread que drena por tempo.
    pub fn new(root: &Path, cfg: &Config, thread: bool) -> Result<Arc<Cache>, String> {
        let cap = alinha8((cfg.bytes.saturating_mul(2)).max(MIN_CAP));
        let mut hidden = None;
        let log = if cfg.ram {
            Log::Ram
        } else {
            let path = if let Some(p) = &cfg.path {
                p.clone()
            } else {
                hidden = Some(".elfo".to_string());
                root.join(".elfo").join("cache.bin")
            };
            if let Some(parent) = path.parent() {
                crate::hostfs::create_dir_all(parent)
                    .map_err(|e| format!("cache: {}: {e}", parent.display()))?;
            }
            let f = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .share_mode(0)
                .open(&path)
                .map_err(|e| {
                    format!(
                        "cache: {}: {e} (outro loader usa este cache?)",
                        path.display()
                    )
                })?;
            Log::CacheFile(f)
        };
        let mut state = State {
            log,
            cap,
            epoch: 0,
            head: 0,
            tail: 0,
            limit: cfg.bytes.max(1),
            pending: 0,
            files: HashMap::new(),
            bypass: HashSet::new(),
            first: None,
            last: Instant::now(),
            error: None,
        };
        if let Log::CacheFile(f) = &state.log {
            let n = recover(f, root);
            if n > 0 {
                eprintln!("[loader] cache: {n} registros recuperados de um encerramento anterior");
            }
            pre_allocate(f, HDR + cap).map_err(|e| format!("cache: reservar o espaco: {e}"))?;
        }
        state.epoch = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(1, |d| d.as_nanos() as u64)
            | 1;
        state.write_hdr().map_err(|e| format!("cache: {e}"))?;
        let c = Arc::new(Cache {
            root: root.to_path_buf(),
            hidden,
            state: Mutex::new(state),
            disabled: AtomicBool::new(false),
        });
        if thread {
            let weak = Arc::downgrade(&c);
            std::thread::Builder::new()
                .name("elfo-cache".into())
                .spawn(move || {
                    loop {
                        std::thread::sleep(Duration::from_millis(50));
                        let Some(c) = weak.upgrade() else { return };
                        super::overlay::tick();
                        if c.disabled.load(Ordering::Relaxed) {
                            continue;
                        }
                        let mut e = c.state.lock().expect("cache envenenado");
                        let stale = e.first.is_some_and(|p| p.elapsed() >= AGE_MAX);
                        if e.pending > 0 && (e.last.elapsed() >= IDLE || stale) {
                            e.drain_everything();
                        }
                    }
                })
                .map_err(|e| format!("cache: {e}"))?;
        }
        Ok(c)
    }

    /// Bytes pendentes a partir dos quais o cache grava.
    pub fn limit(&self) -> u64 {
        self.lock().limit
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().expect("cache envenenado")
    }

    /// Grava `data` no cache do arquivo `host`. `off` é a posição de um `pwrite`; sem ela, a
    /// escrita vai na posição do handle (ou no fim, com `append`). `Ok(None)`: este arquivo não
    /// usa o cache (o chamador grava direto).
    pub fn write(
        &self,
        host: &Path,
        f: &File,
        append: bool,
        off: Option<u64>,
        data: &[u8],
    ) -> io::Result<Option<usize>> {
        if self.disabled.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let mut e = self.lock();
        if let Some(code) = e.error.take() {
            return Err(io::Error::from_raw_os_error(code));
        }
        let k = key(host);
        if e.bypass.contains(&k) {
            return Ok(None);
        }
        // Handle que só acrescenta não escreve em posição: troca por outro quando o tipo muda.
        if e.files.get(&k).is_some_and(|a| a.append && !append) {
            e.drain_everything();
        }
        if !e.files.contains_key(&k) {
            let eof = crate::hostfs::size(host).unwrap_or(0);
            e.files.insert(
                k.clone(),
                CacheFile {
                    h: reopen(f, append, host)?,
                    append,
                    eof,
                    ext: BTreeMap::new(),
                },
            );
        }
        let n = data.len() as u64;
        let pos = if append {
            e.files[&k].eof
        } else if let Some(o) = off {
            o
        } else {
            // Uma chamada só: o cursor avança e a posição antiga sai da conta.
            let mut cursor = f;
            cursor.seek(SeekFrom::Current(n as i64))? - n
        };
        if let Err(er) = e.register(host, pos, data) {
            if !append && off.is_none() {
                let mut cursor = f;
                let _ = cursor.seek(SeekFrom::Start(pos));
            }
            return Err(er);
        }
        let a = e.files.get_mut(&k).expect("entrada criada");
        insert(&mut a.ext, pos, data);
        a.eof = a.eof.max(pos + n);
        e.pending += n;
        e.last = Instant::now();
        let now = e.last;
        e.first.get_or_insert(now);
        if e.pending >= e.limit {
            e.drain_everything();
        }
        Ok(Some(data.len()))
    }

    /// Drena o arquivo `host` e tudo o que fica abaixo dele (se for pasta), antes de uma
    /// operação que olha o disco. Devolve o erro de uma gravação adiada, se houve.
    pub fn before_of(&self, host: &Path) -> Result<(), i32> {
        if self.disabled.load(Ordering::Relaxed) {
            return Ok(());
        }
        let mut e = self.lock();
        if e.files.is_empty() && e.error.is_none() {
            return Ok(());
        }
        let k = key(host);
        let sub = format!("{k}\\");
        if e.files.keys().any(|c| *c == k || c.starts_with(&sub)) {
            e.drain_everything();
        }
        e.error.take().map_or(Ok(()), Err)
    }

    /// O arquivo passa a ser gravado direto (mapeamento): drena e nunca mais usa o cache.
    pub fn release(&self, host: &Path) {
        let _ = self.before_of(host);
        self.lock().bypass.insert(key(host));
    }

    /// Drena tudo e para de usar o cache.
    pub fn turn_off(&self) {
        let mut e = self.lock();
        e.drain_everything();
        self.disabled.store(true, Ordering::SeqCst);
    }

    /// Saída normal: drena e deixa o log vazio.
    fn close(&self) {
        if !self.disabled.load(Ordering::Relaxed) {
            self.lock().drain_everything();
        }
    }
}

/// Reaplica os registros válidos do log nos arquivos do host. Devolve quantos eram.
fn recover(f: &File, root: &Path) -> u64 {
    let mut hdr = [0u8; 40];
    if read_in(f, 0, &mut hdr).is_err()
        || hdr[..8] != MAGIC_HDR
        || fnv(&[&hdr[..32]]) != read_u64(&hdr, 32)
    {
        return 0;
    }
    let (cap, tail, epoch) = (read_u64(&hdr, 8), read_u64(&hdr, 16), read_u64(&hdr, 24));
    if cap < 8 {
        return 0;
    }
    let mut pos = tail;
    let mut n = 0;
    loop {
        let phys = HDR + pos % cap;
        let mut r = [0u8; SIZE_REC];
        if read_in(f, phys, &mut r).is_err() {
            break;
        }
        match read_u32(&r, 0) {
            PAD => {
                let extra = u64::from(read_u32(&r, 4));
                if extra == 0 || pos % cap + extra != cap {
                    break;
                }
                pos += extra;
            }
            REC => {
                let (lc, ld) = (read_u32(&r, 4) as usize, read_u32(&r, 8) as usize);
                let total = alinha8((SIZE_REC + lc + ld) as u64);
                if read_u64(&r, 16) != pos || read_u64(&r, 32) != epoch || total > cap {
                    break;
                }
                let mut body = vec![0u8; lc + ld];
                if read_in(f, phys + SIZE_REC as u64, &mut body).is_err() {
                    break;
                }
                if fnv(&[&r[..40], &body]) != read_u64(&r, 40) {
                    break;
                }
                let host = PathBuf::from(String::from_utf8_lossy(&body[..lc]).into_owned());
                // Só reaplica dentro do volume e em arquivo que ainda existe.
                if host.starts_with(root)
                    && let Ok(target) = OpenOptions::new().write(true).open(&host)
                {
                    let _ = write_in(&target, read_u64(&r, 24), &body[lc..]);
                }
                pos += total;
                n += 1;
            }
            _ => break,
        }
    }
    n
}

/// Cache do volume que contém `host`, se houver.
fn from(host: &Path) -> Option<&'static Arc<Cache>> {
    CACHES.get()?.iter().find(|c| host.starts_with(&c.root))
}

/// Gancho de toda operação por caminho do host.
pub fn path_before(host: &Path) -> Result<(), i32> {
    if !active() {
        return Ok(());
    }
    from(host).map_or(Ok(()), |c| c.before_of(host))
}

/// Esconde da listagem a pasta do log padrão.
pub fn hide(folder: &Path, name: &str) -> bool {
    active()
        && CACHES.get().is_some_and(|v| {
            v.iter()
                .any(|c| c.root == folder && c.hidden.as_deref() == Some(name))
        })
}

/// Drena tudo e desliga os caches (fork, link duro, descritor enviado a outro processo).
pub fn turn_off_global(reason: &str) {
    if !active() {
        return;
    }
    ACTIVE.store(false, Ordering::SeqCst);
    if let Some(v) = CACHES.get() {
        for c in v {
            c.turn_off();
        }
        eprintln!("[loader] aviso: cache de volume desligado ({reason}); gravando direto");
    }
}

/// Morte abrupta (SIGKILL): nada é gravado; o log é que guarda o que faltou.
pub fn abandon() {
    if !active() {
        return;
    }
    ACTIVE.store(false, Ordering::SeqCst);
    if let Some(v) = CACHES.get() {
        for c in v {
            c.disabled.store(true, Ordering::SeqCst);
        }
    }
}

/// Saída normal do processo: nada fica pendente.
pub fn on_exit() {
    if !active() {
        return;
    }
    if let Some(v) = CACHES.get() {
        for c in v {
            c.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("elfo-cache-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).expect("criar pasta");
        p
    }

    fn cfg(bytes: u64) -> Config {
        Config {
            bytes,
            ram: false,
            path: None,
        }
    }

    fn open(p: &Path) -> File {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(p)
            .expect("abrir")
    }

    #[test]
    fn insert_merges_spans() {
        let mut e = BTreeMap::new();
        insert(&mut e, 0, b"abc");
        insert(&mut e, 3, b"def");
        assert_eq!(e.len(), 1);
        insert(&mut e, 10, b"xy");
        assert_eq!(e.len(), 2);
        insert(&mut e, 4, b"1234567");
        assert_eq!(e.len(), 1);
        assert_eq!(e[&0], b"abcd1234567y");
        insert(&mut e, 1, b"ZZ");
        assert_eq!(&e[&0][..4], b"aZZd");
    }

    #[test]
    fn drain_at_before_and_coalesce() {
        let root = folder("drena");
        let c = Cache::new(&root, &cfg(1 << 20), false).expect("cache");
        let target = root.join("a.txt");
        let mut f = open(&target);
        for _ in 0..100 {
            assert_eq!(
                c.write(&target, &f, false, None, b"0123456789")
                    .expect("ok"),
                Some(10)
            );
        }
        // Nada no disco ainda, mas o cursor avançou.
        assert_eq!(std::fs::metadata(&target).expect("meta").len(), 0);
        assert_eq!(f.stream_position().expect("pos"), 1000);
        c.before_of(&target).expect("drena");
        assert_eq!(std::fs::read(&target).expect("ler").len(), 1000);
        f.write_all(b"fim").expect("direto");
        assert_eq!(std::fs::metadata(&target).expect("meta").len(), 1003);
        drop(f);
        drop(c);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn append_continues_at_the_end() {
        let root = folder("append");
        let target = root.join("log.txt");
        std::fs::write(&target, b"ini").expect("criar");
        let c = Cache::new(&root, &cfg(1 << 20), false).expect("cache");
        let f = OpenOptions::new()
            .append(true)
            .open(&target)
            .expect("abrir");
        c.write(&target, &f, true, None, b"-a").expect("ok");
        c.write(&target, &f, true, None, b"-b").expect("ok");
        c.before_of(&root).expect("drena pela pasta");
        assert_eq!(std::fs::read(&target).expect("ler"), b"ini-a-b");
        drop(f);
        drop(c);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn recovers_after_death() {
        let root = folder("morte");
        let target = root.join("d.bin");
        {
            let c = Cache::new(&root, &cfg(1 << 20), false).expect("cache");
            let f = open(&target);
            c.write(&target, &f, false, None, b"AAAA").expect("ok");
            c.write(&target, &f, false, Some(10), b"BB").expect("ok");
            c.write(&target, &f, false, None, b"CC").expect("ok");
            assert_eq!(std::fs::metadata(&target).expect("meta").len(), 0);
            // Cai sem drenar: o Cache some junto com o processo.
        }
        let c = Cache::new(&root, &cfg(1 << 20), false).expect("recupera");
        let b = std::fs::read(&target).expect("ler");
        assert_eq!(&b[..6], b"AAAACC");
        assert_eq!(&b[10..12], b"BB");
        // Uma segunda partida não reaplica nada (o log foi reiniciado).
        std::fs::write(&target, b"novo").expect("sobrescrever");
        drop(c);
        let _c2 = Cache::new(&root, &cfg(1 << 20), false).expect("cache");
        assert_eq!(std::fs::read(&target).expect("ler"), b"novo");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn full_ring_drains_and_continues() {
        let root = folder("anel");
        let target = root.join("g.bin");
        let c = Cache::new(&root, &cfg(300 * 1024), false).expect("cache");
        let f = open(&target);
        let block = vec![7u8; 4096];
        for _ in 0..600 {
            c.write(&target, &f, false, None, &block).expect("ok");
        }
        c.before_of(&target).expect("drena");
        assert_eq!(std::fs::metadata(&target).expect("meta").len(), 600 * 4096);
        drop(f);
        drop(c);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn exclusive_log() {
        let root = folder("excl");
        let _c = Cache::new(&root, &cfg(1 << 20), false).expect("cache");
        assert!(Cache::new(&root, &cfg(1 << 20), false).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ram_does_not_recover() {
        let root = folder("ram");
        let target = root.join("r.bin");
        let ram = Config {
            bytes: 1 << 20,
            ram: true,
            path: None,
        };
        {
            let c = Cache::new(&root, &ram, false).expect("cache");
            let f = open(&target);
            c.write(&target, &f, false, None, b"zz").expect("ok");
        }
        assert_eq!(std::fs::metadata(&target).expect("meta").len(), 0);
        let _ = std::fs::remove_dir_all(&root);
    }
}
