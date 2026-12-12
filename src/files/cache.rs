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

use crate::hostfs::Abre as OpenOptions;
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

const CAB: u64 = 4096;
const MAGIA_CAB: [u8; 8] = *b"ELFOCAC1";
const REC: u32 = 0x3143_4552;
const PAD: u32 = 0x3144_4150;
const TAM_REC: usize = 48;
const OCIOSO: Duration = Duration::from_millis(200);
const IDADE_MAX: Duration = Duration::from_secs(1);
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
fn pre_aloca(f: &File, bytes: u64) -> io::Result<()> {
    let mut tam = bytes as i64;
    // SAFETY: `tam` é o FILE_ALLOCATION_INFORMATION (um i64) e vive durante a chamada.
    let st = unsafe {
        let mut io: IO_STATUS_BLOCK = std::mem::zeroed();
        NtSetInformationFile(
            f.as_raw_handle() as HANDLE,
            &mut io,
            (&raw mut tam).cast(),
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
    pub caminho: Option<PathBuf>,
}

enum Log {
    Arq(File),
    Ram,
}

/// Outro objeto de arquivo para o mesmo arquivo: a posição é própria. Com a cópia do handle
/// (`try_clone`) a posição seria dividida, e a gravação em lote (que a mexe no Windows) deslocaria
/// o `read` e o `write` do convidado. O handle que só acrescenta não depende de posição.
fn reabre(f: &File, append: bool, host: &Path) -> io::Result<File> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_APPEND_DATA, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_DATA,
        ReOpenFile,
    };
    if append {
        return f.try_clone();
    }
    if crate::hostfs::remoto() {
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
struct Arq {
    h: File,
    /// O handle só acrescenta (O_APPEND): os dados são sempre contíguos no fim.
    append: bool,
    /// Fim lógico do arquivo, contando o que ainda não foi gravado.
    eof: u64,
    ext: BTreeMap<u64, Vec<u8>>,
}

struct Estado {
    log: Log,
    cap: u64,
    epoca: u64,
    head: u64,
    tail: u64,
    limite: u64,
    pendente: u64,
    arqs: HashMap<String, Arq>,
    bypass: HashSet<String>,
    primeira: Option<Instant>,
    ultima: Instant,
    erro: Option<i32>,
}

pub struct Cache {
    /// Pasta do volume.
    raiz: PathBuf,
    /// Nome (no volume) a esconder da listagem: a pasta do log padrão.
    oculto: Option<String>,
    est: Mutex<Estado>,
    desligado: AtomicBool,
}

static CACHES: OnceLock<Vec<Arc<Cache>>> = OnceLock::new();
static ATIVO: AtomicBool = AtomicBool::new(false);

/// Algum cache está ligado neste processo? (barato; guarda o caminho comum)
pub fn ativo() -> bool {
    ATIVO.load(Ordering::Relaxed)
}

/// Registra os caches dos volumes da execução (uma vez por processo).
pub fn registra(caches: Vec<Arc<Cache>>) {
    if !caches.is_empty() && CACHES.set(caches).is_ok() {
        ATIVO.store(true, Ordering::SeqCst);
    }
}

fn chave(p: &Path) -> String {
    p.to_string_lossy().to_lowercase()
}

fn fnv(partes: &[&[u8]]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for p in partes {
        for b in *p {
            h = (h ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    h
}

fn alinha8(n: u64) -> u64 {
    (n + 7) & !7
}

fn le_u32(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i..i + 4].try_into().expect("4 bytes"))
}

fn le_u64(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(b[i..i + 8].try_into().expect("8 bytes"))
}

fn grava_em(f: &File, mut off: u64, mut b: &[u8]) -> io::Result<()> {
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

fn le_em(f: &File, mut off: u64, mut b: &mut [u8]) -> io::Result<()> {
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
fn insere(ext: &mut BTreeMap<u64, Vec<u8>>, off: u64, data: &[u8]) {
    let fim = off + data.len() as u64;
    // Caso comum: continua o último trecho.
    if let Some((&k, v)) = ext.iter_mut().next_back()
        && k + v.len() as u64 == off
    {
        v.extend_from_slice(data);
        return;
    }
    let tocados: Vec<u64> = ext
        .range(..=fim)
        .filter(|(k, v)| **k + v.len() as u64 >= off)
        .map(|(k, _)| *k)
        .collect();
    let ini = tocados.first().map_or(off, |k| (*k).min(off));
    let mut fim_novo = fim;
    for k in &tocados {
        fim_novo = fim_novo.max(k + ext[k].len() as u64);
    }
    let mut buf = vec![0u8; (fim_novo - ini) as usize];
    for k in &tocados {
        let v = ext.remove(k).expect("trecho existe");
        buf[(k - ini) as usize..(k - ini) as usize + v.len()].copy_from_slice(&v);
    }
    buf[(off - ini) as usize..(off - ini) as usize + data.len()].copy_from_slice(data);
    ext.insert(ini, buf);
}

impl Estado {
    fn fisico(&self, pos: u64) -> u64 {
        CAB + pos % self.cap
    }

    fn grava_cab(&self) -> io::Result<()> {
        let Log::Arq(f) = &self.log else {
            return Ok(());
        };
        let mut b = [0u8; 40];
        b[..8].copy_from_slice(&MAGIA_CAB);
        b[8..16].copy_from_slice(&self.cap.to_le_bytes());
        b[16..24].copy_from_slice(&self.tail.to_le_bytes());
        b[24..32].copy_from_slice(&self.epoca.to_le_bytes());
        let c = fnv(&[&b[..32]]);
        b[32..40].copy_from_slice(&c.to_le_bytes());
        grava_em(f, 0, &b)
    }

    fn grava_log(&self, pos: u64, b: &[u8]) -> io::Result<()> {
        match &self.log {
            Log::Arq(f) => grava_em(f, self.fisico(pos), b),
            Log::Ram => Ok(()),
        }
    }

    /// Acrescenta um registro ao log, drenando se o anel estiver cheio.
    fn registra(&mut self, host: &Path, off: u64, data: &[u8]) -> io::Result<()> {
        // Sem arquivo de log não há o que registrar: o índice na RAM é tudo.
        if matches!(self.log, Log::Ram) {
            return Ok(());
        }
        let caminho = host.to_string_lossy();
        let total = alinha8((TAM_REC + caminho.len() + data.len()) as u64);
        loop {
            let resto = self.cap - self.head % self.cap;
            let extra = if resto < total { resto } else { 0 };
            if total + extra <= self.cap - (self.head - self.tail) {
                if extra > 0 {
                    if extra >= 8 {
                        let mut p = [0u8; 8];
                        p[..4].copy_from_slice(&PAD.to_le_bytes());
                        p[4..].copy_from_slice(&(extra as u32).to_le_bytes());
                        self.grava_log(self.head, &p)?;
                    }
                    self.head += extra;
                }
                break;
            }
            if self.head == self.tail {
                return Err(io::Error::from_raw_os_error(112)); // ERROR_DISK_FULL
            }
            self.drena_tudo();
        }
        let mut r = Vec::with_capacity(total as usize);
        r.resize(TAM_REC, 0);
        r[..4].copy_from_slice(&REC.to_le_bytes());
        r[4..8].copy_from_slice(&(caminho.len() as u32).to_le_bytes());
        r[8..12].copy_from_slice(&(data.len() as u32).to_le_bytes());
        r[16..24].copy_from_slice(&self.head.to_le_bytes());
        r[24..32].copy_from_slice(&off.to_le_bytes());
        r[32..40].copy_from_slice(&self.epoca.to_le_bytes());
        let c = fnv(&[&r[..40], caminho.as_bytes(), data]);
        r[40..48].copy_from_slice(&c.to_le_bytes());
        r.extend_from_slice(caminho.as_bytes());
        r.extend_from_slice(data);
        r.resize(total as usize, 0);
        self.grava_log(self.head, &r)?;
        self.head += total;
        Ok(())
    }

    /// Grava no destino o que o arquivo tem pendente e solta o handle.
    fn drena_arq(&mut self, a: Arq) {
        let mut falha = None;
        for (off, dados) in &a.ext {
            let mut h = &a.h;
            let r = if a.append {
                h.write_all(dados)
            } else {
                grava_em(&a.h, *off, dados)
            };
            if let Err(e) = r {
                falha = Some(e.raw_os_error().unwrap_or(5));
            }
            self.pendente = self.pendente.saturating_sub(dados.len() as u64);
        }
        if falha.is_some() {
            self.erro = falha;
        }
    }

    /// Grava tudo o que está pendente. Com isso o log inteiro já está no destino e recomeça vazio:
    /// um arquivo nunca é drenado sozinho, para que a recuperação não reaplique um registro velho
    /// por cima de uma escrita posterior.
    fn drena_tudo(&mut self) {
        let arqs: Vec<Arq> = self.arqs.drain().map(|(_, a)| a).collect();
        for a in arqs {
            self.drena_arq(a);
        }
        self.encerra_ciclo();
    }

    fn encerra_ciclo(&mut self) {
        if self.arqs.is_empty() && self.head != self.tail {
            self.tail = self.head;
            let _ = self.grava_cab();
        }
        if self.arqs.is_empty() {
            self.pendente = 0;
            self.primeira = None;
        }
    }
}

impl Cache {
    /// Abre (e recupera) o cache de um volume. `fio` liga a thread que drena por tempo.
    pub fn novo(raiz: &Path, cfg: &Config, fio: bool) -> Result<Arc<Cache>, String> {
        let cap = alinha8((cfg.bytes.saturating_mul(2)).max(MIN_CAP));
        let mut oculto = None;
        let log = if cfg.ram {
            Log::Ram
        } else {
            let caminho = if let Some(p) = &cfg.caminho {
                p.clone()
            } else {
                oculto = Some(".elfo".to_string());
                raiz.join(".elfo").join("cache.bin")
            };
            if let Some(pai) = caminho.parent() {
                crate::hostfs::create_dir_all(pai)
                    .map_err(|e| format!("cache: {}: {e}", pai.display()))?;
            }
            let f = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .share_mode(0)
                .open(&caminho)
                .map_err(|e| {
                    format!(
                        "cache: {}: {e} (outro loader usa este cache?)",
                        caminho.display()
                    )
                })?;
            Log::Arq(f)
        };
        let mut est = Estado {
            log,
            cap,
            epoca: 0,
            head: 0,
            tail: 0,
            limite: cfg.bytes.max(1),
            pendente: 0,
            arqs: HashMap::new(),
            bypass: HashSet::new(),
            primeira: None,
            ultima: Instant::now(),
            erro: None,
        };
        if let Log::Arq(f) = &est.log {
            let n = recupera(f, raiz);
            if n > 0 {
                eprintln!("[loader] cache: {n} registros recuperados de um encerramento anterior");
            }
            pre_aloca(f, CAB + cap).map_err(|e| format!("cache: reservar o espaco: {e}"))?;
        }
        est.epoca = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(1, |d| d.as_nanos() as u64)
            | 1;
        est.grava_cab().map_err(|e| format!("cache: {e}"))?;
        let c = Arc::new(Cache {
            raiz: raiz.to_path_buf(),
            oculto,
            est: Mutex::new(est),
            desligado: AtomicBool::new(false),
        });
        if fio {
            let fraco = Arc::downgrade(&c);
            std::thread::Builder::new()
                .name("elfo-cache".into())
                .spawn(move || {
                    loop {
                        std::thread::sleep(Duration::from_millis(50));
                        let Some(c) = fraco.upgrade() else { return };
                        super::sobre::tique();
                        if c.desligado.load(Ordering::Relaxed) {
                            continue;
                        }
                        let mut e = c.est.lock().expect("cache envenenado");
                        let velho = e.primeira.is_some_and(|p| p.elapsed() >= IDADE_MAX);
                        if e.pendente > 0 && (e.ultima.elapsed() >= OCIOSO || velho) {
                            e.drena_tudo();
                        }
                    }
                })
                .map_err(|e| format!("cache: {e}"))?;
        }
        Ok(c)
    }

    /// Bytes pendentes a partir dos quais o cache grava.
    pub fn limite(&self) -> u64 {
        self.trava().limite
    }

    fn trava(&self) -> std::sync::MutexGuard<'_, Estado> {
        self.est.lock().expect("cache envenenado")
    }

    /// Grava `data` no cache do arquivo `host`. `off` é a posição de um `pwrite`; sem ela, a
    /// escrita vai na posição do handle (ou no fim, com `append`). `Ok(None)`: este arquivo não
    /// usa o cache (o chamador grava direto).
    pub fn escreve(
        &self,
        host: &Path,
        f: &File,
        append: bool,
        off: Option<u64>,
        data: &[u8],
    ) -> io::Result<Option<usize>> {
        if self.desligado.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let mut e = self.trava();
        if let Some(cod) = e.erro.take() {
            return Err(io::Error::from_raw_os_error(cod));
        }
        let k = chave(host);
        if e.bypass.contains(&k) {
            return Ok(None);
        }
        // Handle que só acrescenta não escreve em posição: troca por outro quando o tipo muda.
        if e.arqs.get(&k).is_some_and(|a| a.append && !append) {
            e.drena_tudo();
        }
        if !e.arqs.contains_key(&k) {
            let eof = crate::hostfs::tamanho(host).unwrap_or(0);
            e.arqs.insert(
                k.clone(),
                Arq {
                    h: reabre(f, append, host)?,
                    append,
                    eof,
                    ext: BTreeMap::new(),
                },
            );
        }
        let n = data.len() as u64;
        let pos = if append {
            e.arqs[&k].eof
        } else if let Some(o) = off {
            o
        } else {
            // Uma chamada só: o cursor avança e a posição antiga sai da conta.
            let mut cursor = f;
            cursor.seek(SeekFrom::Current(n as i64))? - n
        };
        if let Err(er) = e.registra(host, pos, data) {
            if !append && off.is_none() {
                let mut cursor = f;
                let _ = cursor.seek(SeekFrom::Start(pos));
            }
            return Err(er);
        }
        let a = e.arqs.get_mut(&k).expect("entrada criada");
        insere(&mut a.ext, pos, data);
        a.eof = a.eof.max(pos + n);
        e.pendente += n;
        e.ultima = Instant::now();
        let agora = e.ultima;
        e.primeira.get_or_insert(agora);
        if e.pendente >= e.limite {
            e.drena_tudo();
        }
        Ok(Some(data.len()))
    }

    /// Drena o arquivo `host` e tudo o que fica abaixo dele (se for pasta), antes de uma
    /// operação que olha o disco. Devolve o erro de uma gravação adiada, se houve.
    pub fn antes_de(&self, host: &Path) -> Result<(), i32> {
        if self.desligado.load(Ordering::Relaxed) {
            return Ok(());
        }
        let mut e = self.trava();
        if e.arqs.is_empty() && e.erro.is_none() {
            return Ok(());
        }
        let k = chave(host);
        let sub = format!("{k}\\");
        if e.arqs.keys().any(|c| *c == k || c.starts_with(&sub)) {
            e.drena_tudo();
        }
        e.erro.take().map_or(Ok(()), Err)
    }

    /// O arquivo passa a ser gravado direto (mapeamento): drena e nunca mais usa o cache.
    pub fn solta(&self, host: &Path) {
        let _ = self.antes_de(host);
        self.trava().bypass.insert(chave(host));
    }

    /// Drena tudo e para de usar o cache.
    pub fn desliga(&self) {
        let mut e = self.trava();
        e.drena_tudo();
        self.desligado.store(true, Ordering::SeqCst);
    }

    /// Saída normal: drena e deixa o log vazio.
    fn fecha(&self) {
        if !self.desligado.load(Ordering::Relaxed) {
            self.trava().drena_tudo();
        }
    }
}

/// Reaplica os registros válidos do log nos arquivos do host. Devolve quantos eram.
fn recupera(f: &File, raiz: &Path) -> u64 {
    let mut cab = [0u8; 40];
    if le_em(f, 0, &mut cab).is_err()
        || cab[..8] != MAGIA_CAB
        || fnv(&[&cab[..32]]) != le_u64(&cab, 32)
    {
        return 0;
    }
    let (cap, tail, epoca) = (le_u64(&cab, 8), le_u64(&cab, 16), le_u64(&cab, 24));
    if cap < 8 {
        return 0;
    }
    let mut pos = tail;
    let mut n = 0;
    loop {
        let fis = CAB + pos % cap;
        let mut r = [0u8; TAM_REC];
        if le_em(f, fis, &mut r).is_err() {
            break;
        }
        match le_u32(&r, 0) {
            PAD => {
                let extra = u64::from(le_u32(&r, 4));
                if extra == 0 || pos % cap + extra != cap {
                    break;
                }
                pos += extra;
            }
            REC => {
                let (lc, ld) = (le_u32(&r, 4) as usize, le_u32(&r, 8) as usize);
                let total = alinha8((TAM_REC + lc + ld) as u64);
                if le_u64(&r, 16) != pos || le_u64(&r, 32) != epoca || total > cap {
                    break;
                }
                let mut corpo = vec![0u8; lc + ld];
                if le_em(f, fis + TAM_REC as u64, &mut corpo).is_err() {
                    break;
                }
                if fnv(&[&r[..40], &corpo]) != le_u64(&r, 40) {
                    break;
                }
                let host = PathBuf::from(String::from_utf8_lossy(&corpo[..lc]).into_owned());
                // Só reaplica dentro do volume e em arquivo que ainda existe.
                if host.starts_with(raiz)
                    && let Ok(alvo) = OpenOptions::new().write(true).open(&host)
                {
                    let _ = grava_em(&alvo, le_u64(&r, 24), &corpo[lc..]);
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
fn de(host: &Path) -> Option<&'static Arc<Cache>> {
    CACHES.get()?.iter().find(|c| host.starts_with(&c.raiz))
}

/// Gancho de toda operação por caminho do host.
pub fn antes_de_caminho(host: &Path) -> Result<(), i32> {
    if !ativo() {
        return Ok(());
    }
    de(host).map_or(Ok(()), |c| c.antes_de(host))
}

/// Esconde da listagem a pasta do log padrão.
pub fn oculta(pasta: &Path, nome: &str) -> bool {
    ativo()
        && CACHES.get().is_some_and(|v| {
            v.iter()
                .any(|c| c.raiz == pasta && c.oculto.as_deref() == Some(nome))
        })
}

/// Drena tudo e desliga os caches (fork, link duro, descritor enviado a outro processo).
pub fn desliga_global(motivo: &str) {
    if !ativo() {
        return;
    }
    ATIVO.store(false, Ordering::SeqCst);
    if let Some(v) = CACHES.get() {
        for c in v {
            c.desliga();
        }
        eprintln!("[loader] aviso: cache de volume desligado ({motivo}); gravando direto");
    }
}

/// Morte abrupta (SIGKILL): nada é gravado; o log é que guarda o que faltou.
pub fn abandona() {
    if !ativo() {
        return;
    }
    ATIVO.store(false, Ordering::SeqCst);
    if let Some(v) = CACHES.get() {
        for c in v {
            c.desligado.store(true, Ordering::SeqCst);
        }
    }
}

/// Saída normal do processo: nada fica pendente.
pub fn ao_sair() {
    if !ativo() {
        return;
    }
    if let Some(v) = CACHES.get() {
        for c in v {
            c.fecha();
        }
    }
}

#[cfg(test)]
mod testes {
    use super::*;

    fn pasta(nome: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("elfo-cache-{nome}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).expect("criar pasta");
        p
    }

    fn cfg(bytes: u64) -> Config {
        Config {
            bytes,
            ram: false,
            caminho: None,
        }
    }

    fn abre(p: &Path) -> File {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(p)
            .expect("abrir")
    }

    #[test]
    fn insere_junta_trechos() {
        let mut e = BTreeMap::new();
        insere(&mut e, 0, b"abc");
        insere(&mut e, 3, b"def");
        assert_eq!(e.len(), 1);
        insere(&mut e, 10, b"xy");
        assert_eq!(e.len(), 2);
        insere(&mut e, 4, b"1234567");
        assert_eq!(e.len(), 1);
        assert_eq!(e[&0], b"abcd1234567y");
        insere(&mut e, 1, b"ZZ");
        assert_eq!(&e[&0][..4], b"aZZd");
    }

    #[test]
    fn drena_ao_antes_de_e_coalesce() {
        let raiz = pasta("drena");
        let c = Cache::novo(&raiz, &cfg(1 << 20), false).expect("cache");
        let alvo = raiz.join("a.txt");
        let mut f = abre(&alvo);
        for _ in 0..100 {
            assert_eq!(
                c.escreve(&alvo, &f, false, None, b"0123456789")
                    .expect("ok"),
                Some(10)
            );
        }
        // Nada no disco ainda, mas o cursor avançou.
        assert_eq!(std::fs::metadata(&alvo).expect("meta").len(), 0);
        assert_eq!(f.stream_position().expect("pos"), 1000);
        c.antes_de(&alvo).expect("drena");
        assert_eq!(std::fs::read(&alvo).expect("ler").len(), 1000);
        f.write_all(b"fim").expect("direto");
        assert_eq!(std::fs::metadata(&alvo).expect("meta").len(), 1003);
        drop(f);
        drop(c);
        let _ = std::fs::remove_dir_all(&raiz);
    }

    #[test]
    fn append_continua_no_fim() {
        let raiz = pasta("append");
        let alvo = raiz.join("log.txt");
        std::fs::write(&alvo, b"ini").expect("criar");
        let c = Cache::novo(&raiz, &cfg(1 << 20), false).expect("cache");
        let f = OpenOptions::new().append(true).open(&alvo).expect("abrir");
        c.escreve(&alvo, &f, true, None, b"-a").expect("ok");
        c.escreve(&alvo, &f, true, None, b"-b").expect("ok");
        c.antes_de(&raiz).expect("drena pela pasta");
        assert_eq!(std::fs::read(&alvo).expect("ler"), b"ini-a-b");
        drop(f);
        drop(c);
        let _ = std::fs::remove_dir_all(&raiz);
    }

    #[test]
    fn recupera_depois_da_morte() {
        let raiz = pasta("morte");
        let alvo = raiz.join("d.bin");
        {
            let c = Cache::novo(&raiz, &cfg(1 << 20), false).expect("cache");
            let f = abre(&alvo);
            c.escreve(&alvo, &f, false, None, b"AAAA").expect("ok");
            c.escreve(&alvo, &f, false, Some(10), b"BB").expect("ok");
            c.escreve(&alvo, &f, false, None, b"CC").expect("ok");
            assert_eq!(std::fs::metadata(&alvo).expect("meta").len(), 0);
            // Cai sem drenar: o Cache some junto com o processo.
        }
        let c = Cache::novo(&raiz, &cfg(1 << 20), false).expect("recupera");
        let b = std::fs::read(&alvo).expect("ler");
        assert_eq!(&b[..6], b"AAAACC");
        assert_eq!(&b[10..12], b"BB");
        // Uma segunda partida não reaplica nada (o log foi reiniciado).
        std::fs::write(&alvo, b"novo").expect("sobrescrever");
        drop(c);
        let _c2 = Cache::novo(&raiz, &cfg(1 << 20), false).expect("cache");
        assert_eq!(std::fs::read(&alvo).expect("ler"), b"novo");
        let _ = std::fs::remove_dir_all(&raiz);
    }

    #[test]
    fn anel_cheio_drena_e_segue() {
        let raiz = pasta("anel");
        let alvo = raiz.join("g.bin");
        let c = Cache::novo(&raiz, &cfg(300 * 1024), false).expect("cache");
        let f = abre(&alvo);
        let bloco = vec![7u8; 4096];
        for _ in 0..600 {
            c.escreve(&alvo, &f, false, None, &bloco).expect("ok");
        }
        c.antes_de(&alvo).expect("drena");
        assert_eq!(std::fs::metadata(&alvo).expect("meta").len(), 600 * 4096);
        drop(f);
        drop(c);
        let _ = std::fs::remove_dir_all(&raiz);
    }

    #[test]
    fn log_exclusivo() {
        let raiz = pasta("excl");
        let _c = Cache::novo(&raiz, &cfg(1 << 20), false).expect("cache");
        assert!(Cache::novo(&raiz, &cfg(1 << 20), false).is_err());
        let _ = std::fs::remove_dir_all(&raiz);
    }

    #[test]
    fn ram_nao_recupera() {
        let raiz = pasta("ram");
        let alvo = raiz.join("r.bin");
        let ram = Config {
            bytes: 1 << 20,
            ram: true,
            caminho: None,
        };
        {
            let c = Cache::novo(&raiz, &ram, false).expect("cache");
            let f = abre(&alvo);
            c.escreve(&alvo, &f, false, None, b"zz").expect("ok");
        }
        assert_eq!(std::fs::metadata(&alvo).expect("meta").len(), 0);
        let _ = std::fs::remove_dir_all(&raiz);
    }
}
