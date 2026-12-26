//! Write-back cache of a volume. A guest write is acknowledged after being
//! recorded in a preallocated file (the log, by default `<volume>/.elfo/cache.bin`) and kept in
//! RAM; the write to the destination file happens later, in contiguous batches (coalesced
//! extents), on idle time, on the amount of pending data, on `fsync` and on exit.
//!
//! The log is the journal: if the loader dies before draining (SIGKILL, crash), the next mount of the
//! volume replays the valid records into the files and warns. This protects against the death of the
//! process, not against power loss (the log sits in the system cache, except with `fsync`).
//! With `storage: ram` the log vanishes, and so does recovery.
//!
//! Coherence: every per-path operation (`resolve`) and every read, `fstat`, `ftruncate`, mapping
//! etc. first drains the file involved; mapping a file turns the cache off for it.
//!
//! Across processes, one of the tree at a time holds pending data (the holder, a word in the tree's
//! shared memory). Another process that is about to look at a cached volume asks for it and waits
//! until the holder has written everything, so no process ever sees the disk without what another one
//! wrote. `fork` writes everything and leaves the turn free: the first of the two that writes takes
//! it. Processes that keep touching the volume at once write directly for a moment.

use crate::hostfs::Open as OpenOptions;
use crate::shape::shared;
use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{self, Seek, SeekFrom, Write};
use std::os::windows::fs::FileExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime};
use windows_sys::Win32::Foundation::{HANDLE, NTSTATUS};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
use windows_sys::Win32::System::SystemInformation::GetTickCount64;
use windows_sys::Win32::System::Threading::{
    CreateEventW, ResetEvent, SetEvent, WaitForSingleObject,
};

const HDR: u64 = 4096;
const MAGIC_HDR: [u8; 8] = *b"ELFOCAC1";
const REC: u32 = 0x3143_4552;
const PAD: u32 = 0x3144_4150;
const SIZE_REC: usize = 48;
const IDLE: Duration = Duration::from_millis(200);
const AGE_MAX: Duration = Duration::from_secs(1);
const MIN_CAP: u64 = 256 * 1024;
/// Time with no new turn after one process had to take it from another.
const BACKOFF_MS: u64 = 200;
/// Wait for a holder that does not answer (it is stuck or suspended from outside).
const PATIENCE: Duration = Duration::from_secs(5);
/// Mapped files the tree remembers; past that the caches are turned off.
const MAPPED: usize = 256;

#[link(name = "ntdll")]
unsafe extern "system" {
    pub(crate) fn NtSetInformationFile(
        file: HANDLE,
        io: *mut IO_STATUS_BLOCK,
        info: *mut std::ffi::c_void,
        len: u32,
        class: u32,
    ) -> NTSTATUS;
}

const FILE_ALLOCATION_INFORMATION: u32 = 19;

/// Reserves the file's clusters (NTFS does not let space run out in the middle of a write).
fn pre_allocate(f: &File, bytes: u64) -> io::Result<()> {
    let mut size = bytes as i64;
    // SAFETY: `size` is the FILE_ALLOCATION_INFORMATION (an i64) and lives during the call.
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
            // SAFETY: pure code conversion.
            unsafe { windows_sys::Win32::Foundation::RtlNtStatusToDosError(st) } as i32,
        ));
    }
    f.set_len(bytes)
}

/// Parameters of a volume's cache.
pub struct Config {
    pub bytes: u64,
    pub ram: bool,
    pub path: Option<PathBuf>,
}

enum Log {
    CacheFile(File),
    Ram,
}

/// Another file object for the same file: the position is its own. With a copy of the handle
/// (`try_clone`) the position would be shared, and the batch write (which moves it on Windows) would shift
/// the guest's `read` and `write`. The append-only handle does not depend on position.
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
        // Inside the AppContainer ReOpenFile is denied: the broker opens it again, by path.
        return OpenOptions::new()
            .write(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .open(host);
    }
    // SAFETY: the handle is valid while `f` exists; the result is a new handle, ours alone.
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
    // SAFETY: freshly created handle that nobody else has.
    Ok(File::from(unsafe { OwnedHandle::from_raw_handle(h) }))
}

/// Pending data of a host file.
struct CacheFile {
    h: File,
    /// The handle only appends (O_APPEND): the data is always contiguous at the end.
    append: bool,
    /// Logical end of the file, counting what has not been written yet.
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
    first: Option<Instant>,
    last: Instant,
    error: Option<i32>,
}

pub struct Cache {
    /// Volume folder.
    root: PathBuf,
    /// Name (in the volume) to hide from listings: the default log folder.
    hidden: Option<String>,
    state: Mutex<State>,
    disabled: AtomicBool,
}

static CACHES: OnceLock<Vec<Arc<Cache>>> = OnceLock::new();
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Is any cache turned on in this process? (cheap; guards the common path)
pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// What the processes of the tree agree on; lives in the tree's shared memory.
pub struct Shared {
    /// Windows pid of the process that may have pending data (0: none).
    holder: AtomicU32,
    /// Something happened that the cache cannot follow (hard link...): everyone writes directly.
    off: AtomicU32,
    /// Tick count before which nobody takes a new turn.
    quiet_until: AtomicU64,
    /// Hashes of the mapped files, which are written directly by every process.
    mapped: [AtomicU64; MAPPED],
}
shared!(Shared {
    holder,
    off,
    quiet_until,
    mapped
});

impl Shared {
    fn is_mapped(&self, hash: u64) -> bool {
        self.mapped
            .iter()
            .map(|m| m.load(Ordering::SeqCst))
            .take_while(|&m| m != 0)
            .any(|m| m == hash)
    }

    fn add_mapped(&self, hash: u64) {
        for m in &self.mapped {
            match m.compare_exchange(0, hash, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => return,
                Err(there) if there == hash => return,
                Err(_) => {}
            }
        }
        self.off.store(1, Ordering::SeqCst);
    }
}

/// The tree's; a process with no tree (unit tests) has its own.
fn shared() -> &'static Shared {
    static ALONE: Shared = Shared {
        holder: AtomicU32::new(0),
        off: AtomicU32::new(0),
        quiet_until: AtomicU64::new(0),
        mapped: [const { AtomicU64::new(0) }; MAPPED],
    };
    crate::tree::cache_shared().unwrap_or(&ALONE)
}

/// Held while pending data is added and while the turn is given up.
static GATE: Mutex<()> = Mutex::new(());
/// The process that has the thread which drains on a timer and answers requests, and that thread.
static KEEPER: Mutex<Option<(u32, std::thread::Thread)>> = Mutex::new(None);

fn gate() -> MutexGuard<'static, ()> {
    GATE.lock().expect("cache gate poisoned")
}

/// The event that asks the holder for its turn; the same for the whole tree.
fn request() -> HANDLE {
    static EVENT: OnceLock<usize> = OnceLock::new();
    *EVENT.get_or_init(|| {
        let name: Vec<u16> = format!("Local\\elfo-cache-{}\0", crate::tree::root())
            .encode_utf16()
            .collect();
        // SAFETY: NUL-terminated name; manual-reset event, not set.
        unsafe { CreateEventW(std::ptr::null(), 1, 0, name.as_ptr()) as usize }
    }) as HANDLE
}

fn tick_count() -> u64 {
    // SAFETY: no preconditions.
    unsafe { GetTickCount64() }
}

/// Before looking at a cached volume: if another process holds pending data, waits for it to write.
fn settle() {
    let holder = shared().holder.load(Ordering::SeqCst);
    if holder != 0 && holder != std::process::id() {
        take_from(holder);
    }
}

/// Asks the holder, if it is `pid`, to write everything and give the turn up. Used before reading what
/// it may have, and before it is killed or stopped.
pub fn take_from(pid: u32) {
    let s = shared();
    if pid == std::process::id() {
        give_up();
        return;
    }
    if s.holder.load(Ordering::SeqCst) != pid {
        return;
    }
    s.quiet_until
        .store(tick_count() + BACKOFF_MS, Ordering::SeqCst);
    let start = Instant::now();
    let mut turns = 0u32;
    while s.holder.load(Ordering::SeqCst) == pid {
        // SAFETY: the tree's event.
        unsafe { SetEvent(request()) };
        turns += 1;
        if turns < 200 {
            std::thread::yield_now();
            continue;
        }
        std::thread::sleep(Duration::from_millis(1));
        let late = start.elapsed() > PATIENCE;
        if late || !crate::tree::exist(pid) {
            if late {
                eprintln!("[loader] warning: volume cache: process {pid} does not answer");
            }
            let _ = s
                .holder
                .compare_exchange(pid, 0, Ordering::SeqCst, Ordering::SeqCst);
        }
    }
}

/// The turn to keep pending data, taken if it is free. `None`: write directly (another process had
/// it, and has written everything by the time this returns).
pub fn hold() -> Option<MutexGuard<'static, ()>> {
    let s = shared();
    if s.off.load(Ordering::SeqCst) != 0 {
        settle();
        return None;
    }
    let me = std::process::id();
    let g = gate();
    let holder = s.holder.load(Ordering::SeqCst);
    if holder == me {
        return Some(g);
    }
    if holder != 0
        || tick_count() < s.quiet_until.load(Ordering::SeqCst)
        || s.holder
            .compare_exchange(0, me, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
    {
        drop(g);
        settle();
        return None;
    }
    // SAFETY: the tree's event; a request left over from the last holder is not for this one.
    unsafe { ResetEvent(request()) };
    for c in CACHES.get().into_iter().flatten() {
        c.resume();
    }
    keep(me);
    Some(g)
}

/// Writes everything and leaves the turn free (request, `fork`, exit).
pub fn give_up() {
    let s = shared();
    let me = std::process::id();
    if s.holder.load(Ordering::SeqCst) != me {
        return;
    }
    let _g = gate();
    crate::files::overlay::everything();
    for c in CACHES.get().into_iter().flatten() {
        if !c.disabled.load(Ordering::Relaxed) {
            c.lock().drain_everything();
        }
    }
    let _ = s
        .holder
        .compare_exchange(me, 0, Ordering::SeqCst, Ordering::SeqCst);
}

/// Wakes the thread of this process, starting it the first time it has the turn.
fn keep(me: u32) {
    let mut keeper = KEEPER.lock().expect("cache keeper poisoned");
    if let Some((pid, thread)) = keeper.as_ref()
        && *pid == me
    {
        thread.unpark();
        return;
    }
    let r = std::thread::Builder::new()
        .name("elfo-cache".into())
        .spawn(move || {
            loop {
                if shared().holder.load(Ordering::SeqCst) != me {
                    // Nothing pending here: asleep until the next turn.
                    std::thread::park();
                    continue;
                }
                // SAFETY: the tree's event.
                let asked = unsafe { WaitForSingleObject(request(), 50) == 0 };
                let _p = crate::threads::port_host();
                if asked {
                    give_up();
                    // SAFETY: the tree's event.
                    unsafe { ResetEvent(request()) };
                }
                crate::files::overlay::tick();
                for c in CACHES.get().into_iter().flatten() {
                    c.drain_idle();
                }
            }
        });
    match r {
        Ok(t) => *keeper = Some((me, t.thread().clone())),
        Err(e) => {
            // Without the thread nobody would answer: no turns for anyone.
            eprintln!("[loader] warning: volume cache: {e}");
            shared().off.store(1, Ordering::SeqCst);
        }
    }
}

/// Registers the caches of the volumes of this run (once per process).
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

/// Merges `data` at `off` into the already-pending extents (the new one wins over the old).
fn insert(ext: &mut BTreeMap<u64, Vec<u8>>, off: u64, data: &[u8]) {
    let end = off + data.len() as u64;
    // Common case: continues the last extent.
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
    let start = touched.first().map_or(off, |k| (*k).min(off));
    let mut end_new = end;
    for k in &touched {
        end_new = end_new.max(k + ext[k].len() as u64);
    }
    let mut buf = vec![0u8; (end_new - start) as usize];
    for k in &touched {
        let v = ext.remove(k).expect("extent exists");
        buf[(k - start) as usize..(k - start) as usize + v.len()].copy_from_slice(&v);
    }
    buf[(off - start) as usize..(off - start) as usize + data.len()].copy_from_slice(data);
    ext.insert(start, buf);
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

    /// Appends a record to the log, draining if the ring is full.
    fn register(&mut self, host: &Path, off: u64, data: &[u8]) -> io::Result<()> {
        // Without a log file there is nothing to record: the RAM index is everything.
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

    /// Writes the file's pending data to the destination and releases the handle.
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

    /// Writes everything that is pending. With that the whole log is already at the destination and restarts empty:
    /// a file is never drained alone, so that recovery does not replay an old record
    /// on top of a later write.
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
    /// Opens (and recovers) a volume's cache.
    pub fn new(root: &Path, cfg: &Config) -> Result<Arc<Cache>, String> {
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
                        "cache: {}: {e} (is another loader using this cache?)",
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
            first: None,
            last: Instant::now(),
            error: None,
        };
        if let Log::CacheFile(f) = &state.log {
            let (n, _) = recover(f, root);
            if n > 0 {
                eprintln!("[loader] cache: {n} records recovered from a previous shutdown");
            }
            pre_allocate(f, HDR + cap).map_err(|e| format!("cache: reserving space: {e}"))?;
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
        Ok(c)
    }

    /// Writes what has been idle or waiting for too long.
    fn drain_idle(&self) {
        if self.disabled.load(Ordering::Relaxed) {
            return;
        }
        let mut e = self.lock();
        let stale = e.first.is_some_and(|p| p.elapsed() >= AGE_MAX);
        if e.pending > 0 && (e.last.elapsed() >= IDLE || stale) {
            e.drain_everything();
        }
    }

    /// Taking the turn: the log goes on from where the last holder left it, and what a holder that
    /// died did not write is written now.
    fn resume(&self) {
        let mut e = self.lock();
        if !e.files.is_empty() {
            return;
        }
        let Log::CacheFile(f) = &e.log else { return };
        let (n, end) = recover(f, &self.root);
        if end == 0 && n == 0 {
            // Unreadable header or a log that never drained: it starts where this process knew it.
            return;
        }
        (e.head, e.tail) = (end, end);
        let _ = e.write_hdr();
    }

    /// Pending bytes from which the cache writes.
    pub fn limit(&self) -> u64 {
        self.lock().limit
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().expect("cache poisoned")
    }

    /// Writes `data` into the cache of file `host`. `off` is the position of a `pwrite`; without it, the
    /// write goes at the handle's position (or at the end, with `append`). `Ok(None)`: this file does not
    /// use the cache (the caller writes directly).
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
        let Some(_turn) = hold() else {
            return Ok(None);
        };
        let mut e = self.lock();
        if let Some(code) = e.error.take() {
            return Err(io::Error::from_raw_os_error(code));
        }
        let k = key(host);
        if shared().is_mapped(fnv(&[k.as_bytes()]) | 1) {
            return Ok(None);
        }
        // An append-only handle does not write at a position: swap it for another when the type changes.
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
            // A single call: the cursor advances and the old position drops out of the count.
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
        let a = e.files.get_mut(&k).expect("entry created");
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

    /// Drains file `host` and everything below it (if it is a folder), before an
    /// operation that looks at the disk. Returns the error of a deferred write, if any.
    pub fn before_of(&self, host: &Path) -> Result<(), i32> {
        settle();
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

    /// The file is from now on written directly (mapping): drain it and never use the cache again.
    pub fn release(&self, host: &Path) {
        let _ = self.before_of(host);
        shared().add_mapped(fnv(&[key(host).as_bytes()]) | 1);
    }

    /// Drains everything and stops using the cache.
    pub fn turn_off(&self) {
        let mut e = self.lock();
        e.drain_everything();
        self.disabled.store(true, Ordering::SeqCst);
    }

    /// Normal exit: drain and leave the log empty.
    fn close(&self) {
        if !self.disabled.load(Ordering::Relaxed) {
            self.lock().drain_everything();
        }
    }
}

/// Replays the valid records of the log into the host files. Returns how many there were, and the
/// position after the last one.
fn recover(f: &File, root: &Path) -> (u64, u64) {
    let mut hdr = [0u8; 40];
    if read_in(f, 0, &mut hdr).is_err()
        || hdr[..8] != MAGIC_HDR
        || fnv(&[&hdr[..32]]) != read_u64(&hdr, 32)
    {
        return (0, 0);
    }
    let (cap, tail, epoch) = (read_u64(&hdr, 8), read_u64(&hdr, 16), read_u64(&hdr, 24));
    if cap < 8 {
        return (0, 0);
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
                // Only replays inside the volume and into a file that still exists.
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
    (n, pos)
}

/// Cache of the volume containing `host`, if any.
fn from(host: &Path) -> Option<&'static Arc<Cache>> {
    CACHES.get()?.iter().find(|c| host.starts_with(&c.root))
}

/// Hook for every host per-path operation.
pub fn path_before(host: &Path) -> Result<(), i32> {
    if !active() {
        return Ok(());
    }
    from(host).map_or(Ok(()), |c| c.before_of(host))
}

/// Hides the default log folder from listings.
pub fn hide(folder: &Path, name: &str) -> bool {
    active()
        && CACHES.get().is_some_and(|v| {
            v.iter()
                .any(|c| c.root == folder && c.hidden.as_deref() == Some(name))
        })
}

/// Drains everything and turns the caches off for the whole tree (hard link, descriptor sent to
/// another process).
pub fn turn_off_global(reason: &str) {
    if !active() {
        return;
    }
    shared().off.store(1, Ordering::SeqCst);
    settle();
    ACTIVE.store(false, Ordering::SeqCst);
    if let Some(v) = CACHES.get() {
        for c in v {
            c.turn_off();
        }
        eprintln!("[loader] warning: volume cache turned off ({reason}); writing directly");
    }
}

/// Abrupt death (SIGKILL): nothing is written; the log is what keeps what was missing.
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

/// Normal process exit: nothing remains pending.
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
        let p = std::path::PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/target/tmp"))
            .join(format!("elfo-cache-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).expect("create folder");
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
            .expect("open")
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
        let root = folder("drain");
        let c = Cache::new(&root, &cfg(1 << 20)).expect("cache");
        let target = root.join("a.txt");
        let mut f = open(&target);
        for _ in 0..100 {
            assert_eq!(
                c.write(&target, &f, false, None, b"0123456789")
                    .expect("ok"),
                Some(10)
            );
        }
        // Nothing on disk yet, but the cursor advanced.
        assert_eq!(std::fs::metadata(&target).expect("meta").len(), 0);
        assert_eq!(f.stream_position().expect("pos"), 1000);
        c.before_of(&target).expect("drain");
        assert_eq!(std::fs::read(&target).expect("read").len(), 1000);
        f.write_all(b"end").expect("direct");
        assert_eq!(std::fs::metadata(&target).expect("meta").len(), 1003);
        drop(f);
        drop(c);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn append_continues_at_the_end() {
        let root = folder("append");
        let target = root.join("log.txt");
        std::fs::write(&target, b"old").expect("create");
        let c = Cache::new(&root, &cfg(1 << 20)).expect("cache");
        let f = OpenOptions::new().append(true).open(&target).expect("open");
        c.write(&target, &f, true, None, b"-a").expect("ok");
        c.write(&target, &f, true, None, b"-b").expect("ok");
        c.before_of(&root).expect("drain via folder");
        assert_eq!(std::fs::read(&target).expect("read"), b"old-a-b");
        drop(f);
        drop(c);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn recovers_after_death() {
        let root = folder("death");
        let target = root.join("d.bin");
        {
            let c = Cache::new(&root, &cfg(1 << 20)).expect("cache");
            let f = open(&target);
            c.write(&target, &f, false, None, b"AAAA").expect("ok");
            c.write(&target, &f, false, Some(10), b"BB").expect("ok");
            c.write(&target, &f, false, None, b"CC").expect("ok");
            assert_eq!(std::fs::metadata(&target).expect("meta").len(), 0);
            // Falls without draining: the Cache vanishes along with the process.
        }
        let c = Cache::new(&root, &cfg(1 << 20)).expect("recover");
        let b = std::fs::read(&target).expect("read");
        assert_eq!(&b[..6], b"AAAACC");
        assert_eq!(&b[10..12], b"BB");
        // A second start replays nothing (the log was reset).
        std::fs::write(&target, b"new").expect("overwrite");
        drop(c);
        let _c2 = Cache::new(&root, &cfg(1 << 20)).expect("cache");
        assert_eq!(std::fs::read(&target).expect("read"), b"new");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn full_ring_drains_and_continues() {
        let root = folder("ring");
        let target = root.join("g.bin");
        let c = Cache::new(&root, &cfg(300 * 1024)).expect("cache");
        let f = open(&target);
        let block = vec![7u8; 4096];
        for _ in 0..600 {
            c.write(&target, &f, false, None, &block).expect("ok");
        }
        c.before_of(&target).expect("drain");
        assert_eq!(std::fs::metadata(&target).expect("meta").len(), 600 * 4096);
        drop(f);
        drop(c);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn exclusive_log() {
        let root = folder("excl");
        let _c = Cache::new(&root, &cfg(1 << 20)).expect("cache");
        assert!(Cache::new(&root, &cfg(1 << 20)).is_err());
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
            let c = Cache::new(&root, &ram).expect("cache");
            let f = open(&target);
            c.write(&target, &f, false, None, b"zz").expect("ok");
        }
        assert_eq!(std::fs::metadata(&target).expect("meta").len(), 0);
        let _ = std::fs::remove_dir_all(&root);
    }
}
