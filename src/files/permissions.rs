//! Virtual permissions for disk files: mode, owner and group live in a loader table,
//! in the memory all containers share, and not in NTFS extended attributes (EA). Creating an EA costs
//! 15 to 90 µs per file (measured); inserting into the table costs under 1 µs.
//!
//! The key is the NTFS identity (`FileId`), which survives `rename` and is the same across hard
//! links; its sequence number keeps a reused record from inheriting the mode of a deleted file.
//! The creation time must not be part of it: NTFS "tunneling" gives a file renamed to a name
//! just freed the creation time of the old one. A record exists only for what departs from the Windows default (file 0755,
//! directory 0755, uid and gid 0). Without a record, the WSL EA applies, if the file has one.
//!
//! Persistence: each guest root (the loader root and each volume) keeps a log of
//! fixed 32-byte records in an alternate stream of the folder itself (`<root>:elfo.perms`),
//! which shows up in no listing and travels with the disk. It is read when the root is registered; each
//! change appends a record (the last one wins). A volume without alternate streams (FAT, some
//! network shares) keeps only the in-memory table.

use crate::hostfs::Open as OpenOptions;
use crate::ram::common::{self, Vector};
use crate::shape::{shapes, shared};
use crate::sys::errno::{EACCES, EPERM};
use std::ffi::c_void;
use std::fs::File;
use std::io::{Read, Write};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::SeqCst};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_INVALID_PARAMETER, GetLastError, HANDLE, NTSTATUS, WAIT_OBJECT_0,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
use windows_sys::Win32::System::Threading::{GetCurrentThreadId, OpenThread, WaitForSingleObject};

pub const HAS_MODE: u32 = 1;
pub const HAS_UID: u32 = 2;
pub const HAS_GID: u32 = 4;
const MAGIC: u32 = 0xE1F0;
const SIZE: usize = 32;
/// Required to open a stream of a directory.
const BACKUP_SEMANTICS: u32 = 0x0200_0000;
const STREAM: &str = ":elfo.perms";
const FILE_FS_ATTRIBUTE_INFORMATION: u32 = 5;
/// Access right to wait on a thread.
const SYNCHRONIZE: u32 = 0x0010_0000;

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQueryVolumeInformationFile(
        file: HANDLE,
        io: *mut IO_STATUS_BLOCK,
        info: *mut c_void,
        len: u32,
        class: u32,
    ) -> NTSTATUS;
}

/// A record: what the guest defined for a file.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reg {
    pub id: u64,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    /// `TEM_*` bits in the low part; `MAGIC` in the high part (validates the record in the log).
    pub flags: u32,
}
shared!(Reg {
    id,
    mode,
    uid,
    gid,
    flags
});

impl Reg {
    fn key(&self) -> u64 {
        self.id
    }
    pub fn has(&self, bit: u32) -> bool {
        self.flags & bit != 0
    }
    fn encode(&self) -> [u8; SIZE] {
        let mut b = [0u8; SIZE];
        b[0..8].copy_from_slice(&self.id.to_le_bytes());
        b[16..20].copy_from_slice(&self.mode.to_le_bytes());
        b[20..24].copy_from_slice(&self.uid.to_le_bytes());
        b[24..28].copy_from_slice(&self.gid.to_le_bytes());
        b[28..32].copy_from_slice(&(self.flags & 0xFFFF | MAGIC << 16).to_le_bytes());
        b
    }
    fn from_bytes(b: &[u8]) -> Option<Reg> {
        let u32_ = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().expect("4 bytes"));
        let flags = u32_(28);
        (flags >> 16 == MAGIC).then(|| Reg {
            id: u64::from_le_bytes(b[0..8].try_into().expect("8 bytes")),
            mode: u32_(16),
            uid: u32_(20),
            gid: u32_(24),
            flags: flags & 0xFFFF,
        })
    }
}

/// Containers that share a volume see each other's `chmod` and `chown`.
fn lock() -> (common::Lock, common::BusLock) {
    (common::lock(), common::bus_lock())
}

/// Where the table is (0 = not created yet). With the lock held, or just to check whether it
/// exists.
fn place() -> *mut u64 {
    // SAFETY: field of the shared block.
    unsafe { &raw mut (*common::bus()).permissions }
}

fn table() -> &'static mut Vector {
    let p = place();
    // SAFETY: header field; zero means "not created yet". With the lock held.
    unsafe {
        if *p == 0 {
            *p = common::sure(|| common::allocate_of::<Vector>(common::bus_base()));
        }
        &mut *(*p as *mut Vector)
    }
}

fn regs() -> &'static mut [Reg] {
    // SAFETY: the vector holds `Reg`. With the lock held.
    unsafe { table().slice::<Reg>() }
}

/// Puts the record in the table, replacing the one with the same key. With the lock held.
fn put(r: Reg) {
    match regs().binary_search_by_key(&r.key(), Reg::key) {
        Ok(i) => regs()[i] = r,
        Err(i) => {
            common::sure(|| table().insert(i, r));
        }
    }
    given().fetch_add(1, SeqCst);
}

fn given() -> &'static AtomicU64 {
    // SAFETY: a field of the bus, only touched atomically.
    unsafe { &(*common::bus()).given }
}

/// How many times a mode or an owner was given, by every container: with the same count and the
/// same folders, who could go through a folder still can.
pub fn count() -> u64 {
    given().load(SeqCst)
}

/// Creations that may be in progress at once before the next one waits for a place.
const BORN: usize = 128;
/// Times a refusal is checked again. Each one waits for the names being born when it happened,
/// so only a name born anew in between can cause another.
const ROUNDS: u32 = 4;
/// Longest wait for a creator that is alive and does not move (suspended).
const PATIENCE: Duration = Duration::from_secs(5);

/// The new names on disk whose owner and mode are being recorded. In the bus: containers that
/// share a volume judge each other's names (zeroed is empty).
#[repr(C)]
pub struct Creations {
    /// Who is creating: thread id in the high half, a ticket in the low one; 0 is free.
    slots: [AtomicU64; BORN],
    finished: AtomicU64,
    tickets: AtomicU32,
}
shared!(Creations {
    slots,
    finished,
    tickets
});

/// What is kept in the common memory.
pub const KEPT: &[u64] = shapes!(Reg);

fn creations() -> &'static Creations {
    // SAFETY: field of the shared block, mapped for good; only atomics.
    unsafe { &(*common::bus()).creations }
}

/// Whether the thread certainly ended (not merely closed to this process).
fn ended(tid: u32) -> bool {
    // SAFETY: opens only to wait on; handle closed right after.
    unsafe {
        let h = OpenThread(SYNCHRONIZE, 0, tid);
        if h.is_null() {
            return GetLastError() == ERROR_INVALID_PARAMETER;
        }
        let r = WaitForSingleObject(h, 0) == WAIT_OBJECT_0;
        CloseHandle(h);
        r
    }
}

impl Creations {
    /// Waits for the creation `owner` holds in `slot` to end; false if it did not in time.
    fn wait(slot: &AtomicU64, owner: u64, since: Instant) -> bool {
        let mut tries = 0u32;
        while slot.load(SeqCst) == owner {
            tries += 1;
            if tries < 64 {
                std::thread::yield_now();
                continue;
            }
            // Killed in the middle of a creation: nobody else would free the place.
            if ended((owner >> 32) as u32) {
                let _ = slot.compare_exchange(owner, 0, SeqCst, SeqCst);
            } else if since.elapsed() >= PATIENCE {
                return false;
            } else {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        true
    }

    /// Takes a free place; None if all stayed taken by creators that do not move.
    fn enter(&self) -> Option<(&AtomicU64, u64)> {
        // SAFETY: no arguments.
        let tid = unsafe { GetCurrentThreadId() };
        let ticket = self.tickets.fetch_add(1, SeqCst);
        let owner = u64::from(tid) << 32 | u64::from(ticket);
        // Thread ids are multiples of 4.
        let first = tid as usize / 4;
        let since = Instant::now();
        loop {
            for i in 0..BORN {
                let slot = &self.slots[(first + i) % BORN];
                if slot.compare_exchange(0, owner, SeqCst, SeqCst).is_ok() {
                    return Some((slot, owner));
                }
            }
            let slot = &self.slots[first % BORN];
            let other = slot.load(SeqCst);
            if other != 0 && !Self::wait(slot, other, since) {
                return None;
            }
        }
    }
}

/// Held from before a new name appears on disk until its owner and mode are in the table, so
/// that others do not judge it by the defaults (see `settled`).
pub struct Creation(Option<(&'static AtomicU64, u64)>);

impl Creation {
    pub fn start() -> Self {
        Creation(creations().enter())
    }

    /// Called once the name is on disk, before its owner and mode are recorded. For the tests,
    /// `ELFO_SLOW_CREATION` (milliseconds) holds the creator here, as a busy machine would.
    pub fn named(&self) {
        static SLOW: OnceLock<u64> = OnceLock::new();
        let ms = *SLOW.get_or_init(|| {
            let v = std::env::var("ELFO_SLOW_CREATION").ok();
            v.and_then(|v| v.parse().ok()).unwrap_or(0)
        });
        if ms > 0 {
            std::thread::sleep(Duration::from_millis(ms));
        }
    }
}

impl Drop for Creation {
    fn drop(&mut self) {
        // Counted before the place is freed: whoever finds it free sees the count.
        creations().finished.fetch_add(1, SeqCst);
        if let Some((slot, owner)) = self.0 {
            let _ = slot.compare_exchange(owner, 0, SeqCst, SeqCst);
        }
    }
}

/// Runs a permission check. A refusal that may come from a name still being created is checked
/// again once that creation ends: on Linux a name is born with its owner and mode.
pub fn settled<T>(mut check: impl FnMut() -> Result<T, i64>) -> Result<T, i64> {
    let creations = creations();
    for _ in 0..ROUNDS {
        let before = creations.finished.load(SeqCst);
        let answer = check();
        if !matches!(answer, Err(e) if e == -EACCES || e == -EPERM) {
            return answer;
        }
        let born: [u64; BORN] = std::array::from_fn(|i| creations.slots[i].load(SeqCst));
        if born.iter().all(|&o| o == 0) && creations.finished.load(SeqCst) == before {
            return answer;
        }
        let since = Instant::now();
        for (slot, &owner) in creations.slots.iter().zip(&born) {
            if owner != 0 && !Creations::wait(slot, owner, since) {
                return answer;
            }
        }
    }
    check()
}

/// A file's record, if the guest defined anything for it.
pub fn query(id: u64) -> Option<Reg> {
    // Read without the lock: if nobody defined anything, `stat` pays nothing.
    // SAFETY: header field, read at a glance.
    if unsafe { place().read_volatile() } == 0 {
        return None;
    }
    let _t = lock();
    let r = regs();
    r.binary_search_by_key(&id, Reg::key).ok().map(|i| r[i])
}

struct Root {
    /// How the loader knows it (resolved paths start with it).
    prefix: PathBuf,
    /// Absolute path of the log stream.
    stream: PathBuf,
    /// Append handle, belonging to this process (the handle is not valid in another process).
    file: Option<(u32, Option<File>)>,
}

static ROOTS: Mutex<Vec<Root>> = Mutex::new(Vec::new());

fn open_log(stream: &Path) -> Option<File> {
    OpenOptions::new()
        .append(true)
        .create(true)
        .custom_flags(BACKUP_SEMANTICS)
        .open(stream)
        .ok()
}

/// The records of a log that still count, in key order: the last one of each file. With
/// `numbered`, an identity is a record number (low 48 bits) and the times that record was used: it
/// holds one file at a time, so a later record with the same number tells that the earlier file
/// was deleted. Without it those of deleted files would pile up for as long as the volume lives.
fn live(log: &[u8], numbered: bool) -> Vec<Reg> {
    let file = |r: &Reg| {
        if numbered {
            r.id & 0xFFFF_FFFF_FFFF
        } else {
            r.id
        }
    };
    let mut all: Vec<Reg> = log
        .as_chunks::<SIZE>()
        .0
        .iter()
        .filter_map(|c| Reg::from_bytes(c))
        .collect();
    // The sort is stable: after the reversal the latest of each file comes first and stays.
    all.reverse();
    all.sort_by_key(file);
    all.dedup_by_key(|r| file(r));
    all.sort_unstable_by_key(Reg::key);
    all
}

/// Whether the file system of `dir` numbers files as NTFS does.
fn numbers_records(dir: &Path) -> bool {
    let Ok(f) = OpenOptions::new()
        .access_mode(0)
        .custom_flags(BACKUP_SEMANTICS)
        .open(dir)
    else {
        return false;
    };
    // FILE_FS_ATTRIBUTE_INFORMATION: attributes, longest name, length of the name, name.
    let mut info = [0u32; 3 + 16];
    // SAFETY: the structure is only integers.
    let mut io: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
    // SAFETY: valid handle; the output has the length given.
    let status = unsafe {
        NtQueryVolumeInformationFile(
            f.as_raw_handle() as HANDLE,
            &mut io,
            info.as_mut_ptr().cast(),
            size_of_val(&info) as u32,
            FILE_FS_ATTRIBUTE_INFORMATION,
        )
    };
    let ntfs = [
        u32::from_le_bytes(*b"N\0T\0"),
        u32::from_le_bytes(*b"F\0S\0"),
    ];
    status >= 0 && info[2] == 8 && info[3..5] == ntfs
}

/// Registers a guest root and loads its log into the table.
pub fn register_root(dir: &Path) {
    let Ok(abs) = std::path::absolute(dir) else {
        return;
    };
    let mut stream = abs.into_os_string();
    stream.push(STREAM);
    let stream = PathBuf::from(stream);
    {
        let mut rs = ROOTS.lock().expect("roots");
        if rs.iter().any(|r| r.prefix == dir) {
            return;
        }
        rs.push(Root {
            prefix: dir.to_path_buf(),
            stream: stream.clone(),
            file: None,
        });
    }
    let mut bytes = Vec::new();
    if let Ok(mut f) = OpenOptions::new()
        .read(true)
        .custom_flags(BACKUP_SEMANTICS)
        .open(&stream)
    {
        let _ = f.read_to_end(&mut bytes);
    }
    let read = bytes.len() / SIZE;
    let live = live(&bytes, crate::hostfs::own(dir) && numbers_records(dir));
    let _t = lock();
    for &r in &live {
        put(r);
    }
    // Too many stale records in the log: rewrite with only those that still count.
    if read > 4096 && read > 4 * live.len() {
        let new: Vec<u8> = live.iter().flat_map(Reg::encode).collect();
        if let Ok(mut f) = OpenOptions::new()
            .write(true)
            .truncate(true)
            .custom_flags(BACKUP_SEMANTICS)
            .open(&stream)
        {
            let _ = f.write_all(&new);
        }
    }
}

/// Sets mode, owner and/or group of file `path` (with identity `id`): updates the
/// table and appends the record to the log of the root that contains the path.
pub fn define(path: &Path, id: u64, mode: Option<u32>, uid: Option<u32>, gid: Option<u32>) {
    let reg = {
        let _t = lock();
        let mut r = match regs().binary_search_by_key(&id, Reg::key) {
            Ok(i) => regs()[i],
            Err(_) => Reg {
                id,
                mode: 0,
                uid: 0,
                gid: 0,
                flags: 0,
            },
        };
        if let Some(m) = mode {
            (r.mode, r.flags) = (m, r.flags | HAS_MODE);
        }
        if let Some(u) = uid {
            (r.uid, r.flags) = (u, r.flags | HAS_UID);
        }
        if let Some(g) = gid {
            (r.gid, r.flags) = (g, r.flags | HAS_GID);
        }
        put(r);
        r
    };
    let mut rs = ROOTS.lock().expect("roots");
    // The root with the longest prefix that contains the path.
    let Some(root) = rs
        .iter_mut()
        .filter(|r| path.starts_with(&r.prefix))
        .max_by_key(|r| r.prefix.components().count())
    else {
        return;
    };
    let self_pid = std::process::id();
    if root.file.as_ref().is_none_or(|(p, _)| *p != self_pid) {
        root.file = Some((self_pid, open_log(&root.stream)));
    }
    if let Some((_, Some(f))) = root.file.as_mut() {
        let _ = f.write_all(&reg.encode());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_round_trips_in_bytes() {
        let r = Reg {
            id: 7,
            mode: 0o100644,
            uid: 1000,
            gid: 100,
            flags: HAS_MODE | HAS_UID,
        };
        assert_eq!(Reg::from_bytes(&r.encode()), Some(r));
        let mut bad = r.encode();
        bad[31] = 0;
        assert_eq!(Reg::from_bytes(&bad), None);
    }

    #[test]
    fn a_reused_file_record_drops_the_deleted_file() {
        let reg = |id, mode| Reg {
            id,
            mode,
            uid: 0,
            gid: 0,
            flags: HAS_MODE,
        };
        let old = (1 << 48) | 40;
        let new = (2 << 48) | 40;
        let other = (1 << 48) | 41;
        let log: Vec<u8> = [reg(old, 1), reg(other, 2), reg(new, 3), reg(other, 4)]
            .iter()
            .flat_map(Reg::encode)
            .collect();
        assert_eq!(live(&log, true), [reg(other, 4), reg(new, 3)]);
        assert_eq!(live(&log, false), [reg(old, 1), reg(other, 4), reg(new, 3)]);
    }

    #[test]
    fn the_project_folder_is_on_a_file_system_that_numbers_records() {
        assert!(numbers_records(Path::new(".")));
    }
}
