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
//! network shares) keeps only the in-memory table. A program that makes and deletes files all day
//! leaves a record of each: once they add up, whoever registers the root while nobody writes to its
//! log takes out those of files that are gone (see `tidy`).

use crate::files::meta::{S_IFMT, S_IFREG};
use crate::hostfs::Open as OpenOptions;
use crate::ram::common;
use crate::shape::{shapes, shared};
use crate::sys::errno::{EACCES, EPERM};
use std::collections::HashSet;
use std::ffi::c_void;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::SeqCst};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_INVALID_PARAMETER, ERROR_SHARING_VIOLATION, GetLastError, HANDLE, NTSTATUS,
    WAIT_OBJECT_0,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
use windows_sys::Win32::System::Threading::{GetCurrentThreadId, OpenThread, WaitForSingleObject};

pub const HAS_MODE: u32 = 1;
pub const HAS_UID: u32 = 2;
pub const HAS_GID: u32 = 4;
const HAS: u32 = HAS_MODE | HAS_UID | HAS_GID;
/// In memory only: the place in the table is taken.
const TAKEN: u32 = 8;
/// In memory only: the bits above tell the disk the file is on (0: not one that numbers files as
/// NTFS does).
const DISK: u32 = 4;
const MAGIC: u32 = 0xE1F0;
/// Of the record that ends what `tidy` left: not one of a file, versions without it skip it.
const TIDIED: u32 = 0xE1F1;
const SIZE: usize = 32;
/// Required to open a stream of a directory.
const BACKUP_SEMANTICS: u32 = 0x0200_0000;
const STREAM: &str = ":elfo.perms";
const FILE_FS_VOLUME_INFORMATION: u32 = 1;
const FILE_FS_DEVICE_INFORMATION: u32 = 4;
const FILE_FS_ATTRIBUTE_INFORMATION: u32 = 5;
const FILE_REMOTE_DEVICE: u32 = 0x10;
const STATUS_BUFFER_OVERFLOW: NTSTATUS = 0x8000_0005_u32 as i32;
/// An NTFS identity is the number of a record, in these bits, and the times it was used.
const NUMBER: u64 = 0xFFFF_FFFF_FFFF;
/// Spreads the numbers of records over the table.
const SPREAD: u64 = 0x9E37_79B9_7F4A_7C15;
/// Access right to wait on a thread.
const SYNCHRONIZE: u32 = 0x0010_0000;
/// Records added to a log before it is worth looking at which ones still count.
const MANY: usize = 4096;
/// Longest a start looks for files that are gone. The next one goes on from there.
const LOOKING: Duration = Duration::from_millis(500);
/// Threads that look for them.
const LOOKERS: usize = 8;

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
    /// `HAS_*` bits. In the log, `MAGIC` in the high part (validates the record); in the table,
    /// `TAKEN` and the disk.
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
    pub fn has(&self, bit: u32) -> bool {
        self.flags & bit != 0
    }
    fn encode(&self) -> [u8; SIZE] {
        let mut b = [0u8; SIZE];
        b[0..8].copy_from_slice(&self.id.to_le_bytes());
        b[16..20].copy_from_slice(&self.mode.to_le_bytes());
        b[20..24].copy_from_slice(&self.uid.to_le_bytes());
        b[24..28].copy_from_slice(&self.gid.to_le_bytes());
        b[28..32].copy_from_slice(&(self.flags & HAS | MAGIC << 16).to_le_bytes());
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
            flags: flags & HAS,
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

/// The table: a block of the bus with this and then the places, a power of two of them. A file is
/// looked for from the place its record number falls on, so that nothing moves when one comes or
/// goes, however many there are. Up to three quarters are taken.
#[repr(C)]
struct Head {
    places: u64,
    taken: u64,
}
// With what tells a place that is taken, and where a file is looked for.
shared!(Head { places, taken } TAKEN, DISK, NUMBER, SPREAD);

/// The table, None if nobody defined anything. With the lock held.
fn table() -> Option<(&'static mut Head, &'static mut [Reg])> {
    // SAFETY: header field; a block made by `room`. With the lock held.
    unsafe {
        let at = *place();
        (at != 0).then(|| table_at(at, (*(at as *const Head)).places))
    }
}

/// # Safety
/// `at` is a block of the size `places` take, zeroed or filled by `room`, and the lock is held.
unsafe fn table_at(at: u64, places: u64) -> (&'static mut Head, &'static mut [Reg]) {
    // SAFETY: of the caller; `Reg` is only integers.
    unsafe {
        let head = &mut *(at as *mut Head);
        head.places = places;
        let first = std::ptr::from_mut(head).add(1).cast::<Reg>();
        (head, std::slice::from_raw_parts_mut(first, places as usize))
    }
}

/// What the block has after its head, in bytes.
fn after(places: u64) -> usize {
    places as usize * size_of::<Reg>()
}

/// Makes `more` files fit. With the lock held.
fn room(more: usize) {
    let (places, taken) = table().map_or((0, 0), |(h, _)| (h.places, h.taken));
    let need = taken + more as u64;
    if need * 4 <= places * 3 {
        return;
    }
    let new = (need * 4 / 3 + 1).next_power_of_two().max(256);
    let at = common::sure(|| common::allocate_with::<Head>(common::bus_base(), after(new)));
    // SAFETY: the block just made, with this layout. With the lock held.
    let (head, regs) = unsafe { table_at(at, new) };
    for r in table().iter().flat_map(|(_, regs)| regs.iter()) {
        if r.flags & TAKEN != 0 {
            let i = look(regs, r.id, 0).0;
            regs[i.unwrap_or_else(|free| free)] = *r;
            head.taken += 1;
        }
    }
    // Seen only when all is in it: this process may be killed at any moment.
    // SAFETY: header field. With the lock held.
    let before = unsafe { std::mem::replace(&mut *place(), at) };
    common::release_with::<Head>(before, after(places));
}

/// Where the file `id` is, or the free place for it; and where an earlier file of `disk` with the
/// same record number is, which was deleted then: a record holds one file at a time.
fn look(regs: &[Reg], id: u64, disk: u32) -> (Result<usize, usize>, Option<usize>) {
    let all = regs.len() - 1;
    let mut i = ((id & NUMBER).wrapping_mul(SPREAD) >> 32) as usize & all;
    let mut other = None;
    loop {
        let r = &regs[i];
        if r.flags & TAKEN == 0 {
            return (Err(i), other);
        }
        if r.id == id {
            return (Ok(i), other);
        }
        if disk != 0 && r.flags >> DISK == disk && (r.id ^ id) & NUMBER == 0 {
            other = Some(i);
        }
        i = (i + 1) & all;
    }
}

/// Puts the record of a file of `disk` in the table, in the place of the one it had. With `old`,
/// from a log, only if the table does not know better. With the lock held.
fn put(r: Reg, disk: u32, old: bool) {
    room(1);
    let (head, regs) = table().expect("there is room");
    let i = match look(regs, r.id, disk) {
        (Ok(_), _) if old => return,
        (Ok(i), _) => i,
        // The times it was used go around.
        (Err(_), Some(i))
            if old && ((r.id >> 48) as u16).wrapping_sub((regs[i].id >> 48) as u16) > 1 << 15 =>
        {
            return;
        }
        (Err(_), Some(i)) => i,
        (Err(i), None) => {
            head.taken += 1;
            i
        }
    };
    regs[i] = Reg {
        flags: r.flags & HAS | TAKEN | disk << DISK,
        ..r
    };
    if of_a_folder(&r) {
        given().fetch_add(1, SeqCst);
    }
}

/// Whether the record may be of a folder: not all of them tell.
fn of_a_folder(r: &Reg) -> bool {
    !r.has(HAS_MODE) || r.mode & S_IFMT != S_IFREG
}

/// What the table knows of the file `id`. With the lock held.
fn known(id: u64) -> Option<Reg> {
    let (_, regs) = table()?;
    look(regs, id, 0).0.ok().map(|i| regs[i])
}

fn given() -> &'static AtomicU64 {
    // SAFETY: a field of the bus, only touched atomically.
    unsafe { &(*common::bus()).given }
}

/// How many times a mode or an owner was given to a folder, by every container: with the same count
/// and the same folders, who could go through a folder still can.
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
pub const KEPT: &[u64] = shapes!(Head, Reg);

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
    known(id)
}

struct Root {
    /// How the loader knows it (resolved paths start with it).
    prefix: PathBuf,
    /// Absolute path of the log stream.
    stream: PathBuf,
    /// Append handle, belonging to this process (the handle is not valid in another process).
    file: Option<(u32, Option<File>)>,
    /// The disk it is on, as in [`Reg::flags`]. A link made on the Windows side does not take the
    /// guest out of it, so all that is recorded in its log is there.
    disk: u32,
}

static ROOTS: Mutex<Vec<Root>> = Mutex::new(Vec::new());

/// The root that records what happens to `path`: the one with the longest prefix that has it.
fn root_of<'a>(roots: &'a mut [Root], path: &Path) -> Option<&'a mut Root> {
    roots
        .iter_mut()
        .filter(|r| path.starts_with(&r.prefix))
        .max_by_key(|r| r.prefix.components().count())
}

/// Opens a log, which for a moment may be only of who tidies it.
fn open_log(stream: &Path, how: &mut OpenOptions) -> io::Result<File> {
    let since = Instant::now();
    loop {
        match how.custom_flags(BACKUP_SEMANTICS).open(stream) {
            Err(e)
                if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32)
                    && since.elapsed() < PATIENCE =>
            {
                std::thread::sleep(Duration::from_millis(1));
            }
            r => return r,
        }
    }
}

/// The records of a log that still count, in its order: the last one of each file. With
/// `numbered`, a record number holds one file at a time, so a later record with the same number
/// tells that the earlier file was deleted.
fn live(log: &[u8], numbered: bool) -> Vec<Reg> {
    let mut seen = HashSet::new();
    let mut all: Vec<Reg> = log
        .as_chunks::<SIZE>()
        .0
        .iter()
        .rev()
        .filter_map(|c| Reg::from_bytes(c))
        .filter(|r| seen.insert(if numbered { r.id & NUMBER } else { r.id }))
        .collect();
    all.reverse();
    all
}

/// How many records the last [`tidy`] left at the start of a log, and the one the next goes on
/// from (0: it saw them all).
fn tidied(log: &[u8]) -> (usize, usize) {
    let all = log.as_chunks::<SIZE>().0;
    let mark = |b: &[u8; SIZE]| b[28..] == (TIDIED << 16).to_le_bytes();
    all.iter().rposition(mark).map_or((0, 0), |n| {
        let next = u64::from_le_bytes(all[n][..8].try_into().expect("8 bytes"));
        (n, next as usize)
    })
}

/// Whether so much was added to a log since it was last tidied that doing it again pays, or that
/// was left unfinished.
fn untidy(log: &[u8]) -> bool {
    let (kept, next) = tidied(log);
    let added = log.len() / SIZE - kept;
    next != 0 || added > MANY && added > kept / 2
}

/// Drops from `live`, from `next` on, the files that are no longer on the disk of `root`, for as
/// long as [`LOOKING`]. Returns where the next time goes on from.
fn drop_gone(root: &File, live: &mut Vec<Reg>, next: usize) -> usize {
    use crate::hostfs::gone_by_id;
    // Not every way to a disk opens files by their identity.
    if !matches!(super::disk::read_stat(root), Ok((_, id)) if !gone_by_id(root, id)) {
        return 0;
    }
    let first = if next < live.len() { next } else { 0 };
    let until = Instant::now() + LOOKING;
    const PIECE: usize = 256;
    let pieces: Vec<&[Reg]> = live[first..].chunks(PIECE).collect();
    let answers: Vec<OnceLock<Vec<bool>>> = pieces.iter().map(|_| OnceLock::new()).collect();
    let turn = AtomicU64::new(0);
    let work = || {
        while Instant::now() < until {
            let n = turn.fetch_add(1, SeqCst) as usize;
            let Some(piece) = pieces.get(n) else {
                return;
            };
            let _ = answers[n].set(piece.iter().map(|r| gone_by_id(root, r.id)).collect());
        }
    };
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    std::thread::scope(|s| {
        for _ in 1..threads.min(LOOKERS).min(pieces.len()) {
            // Without it the others do its part.
            let _ = std::thread::Builder::new().spawn_scoped(s, work);
        }
        work();
    });
    // Up to the first one there was no time for.
    let gone: Vec<bool> = answers
        .into_iter()
        .map_while(OnceLock::into_inner)
        .flatten()
        .collect();
    let seen = first + gone.len();
    let all = seen == live.len();
    let mut i = 0;
    live.retain(|_| {
        i += 1;
        i <= first || !gone.get(i - 1 - first).is_some_and(|&g| g)
    });
    if all {
        0
    } else {
        seen - gone.iter().filter(|&&g| g).count()
    }
}

/// Leaves in the log, `log` when it was read, only `live`, unless somebody has it open. Each record
/// goes to where it was or before, in the same order: ended in the middle, it still says the same.
fn tidy(stream: &Path, log: &[u8], live: &[Reg], next: usize) -> io::Result<()> {
    let mut f = OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .custom_flags(BACKUP_SEMANTICS)
        .open(stream)?;
    let mut now = Vec::new();
    f.read_to_end(&mut now)?;
    // Another container wrote or tidied: the next start does it.
    if now != log {
        return Ok(());
    }
    let mut new: Vec<u8> = live.iter().flat_map(Reg::encode).collect();
    let mut mark = [0; SIZE];
    mark[..8].copy_from_slice(&(next as u64).to_le_bytes());
    mark[28..].copy_from_slice(&(TIDIED << 16).to_le_bytes());
    new.extend(mark);
    f.seek(SeekFrom::Start(0))?;
    f.write_all(&new)?;
    f.set_len(new.len() as u64)
}

/// Which local disk `f` is on, if its file system numbers files as NTFS does; 0 otherwise.
fn disk_of(f: &File) -> u32 {
    let ask = |class, info: &mut [u32]| {
        // SAFETY: the structure is only integers.
        let mut io: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
        // SAFETY: valid handle; the output has the length given.
        let status = unsafe {
            NtQueryVolumeInformationFile(
                f.as_raw_handle() as HANDLE,
                &mut io,
                info.as_mut_ptr().cast(),
                size_of_val(info) as u32,
                class,
            )
        };
        // The name of a volume may not fit: what comes before it is there.
        status >= 0 || status == STATUS_BUFFER_OVERFLOW
    };
    // Attributes, longest name, length of the name, name.
    let mut system = [0u32; 3 + 16];
    // Type and characteristics. A server may say NTFS and number its files in another way.
    let mut device = [0u32; 2];
    // Creation time (2), serial number, and more.
    let mut volume = [0u32; 6 + 32];
    let ntfs = [
        u32::from_le_bytes(*b"N\0T\0"),
        u32::from_le_bytes(*b"F\0S\0"),
    ];
    if ask(FILE_FS_ATTRIBUTE_INFORMATION, &mut system)
        && system[2] == 8
        && system[3..5] == ntfs
        && ask(FILE_FS_DEVICE_INFORMATION, &mut device)
        && device[1] & FILE_REMOTE_DEVICE == 0
        && ask(FILE_FS_VOLUME_INFORMATION, &mut volume)
    {
        ((volume[2] ^ volume[2] >> 28) & (u32::MAX >> DISK)).max(1)
    } else {
        0
    }
}

/// Registers a guest root and loads its log into the table.
pub fn register_root(dir: &Path) {
    let Ok(abs) = std::path::absolute(dir) else {
        return;
    };
    let mut stream = abs.into_os_string();
    stream.push(STREAM);
    let stream = PathBuf::from(stream);
    let here = OpenOptions::new()
        .access_mode(0)
        .custom_flags(BACKUP_SEMANTICS)
        .open(dir)
        .ok();
    let disk = here.as_ref().map_or(0, disk_of);
    {
        let mut rs = ROOTS.lock().expect("roots");
        if rs.iter().any(|r| r.prefix == dir) {
            return;
        }
        rs.push(Root {
            prefix: dir.to_path_buf(),
            stream: stream.clone(),
            file: None,
            disk,
        });
    }
    let mut log = Vec::new();
    if let Ok(mut f) = open_log(&stream, OpenOptions::new().read(true)) {
        let _ = f.read_to_end(&mut log);
    }
    let mut live = live(&log, disk != 0);
    if untidy(&log) {
        let next = match &here {
            Some(f) if disk != 0 => drop_gone(f, &mut live, tidied(&log).1),
            _ => 0,
        };
        let _ = tidy(&stream, &log, &live, next);
    }
    // The lock is of every container: they do not wait for the whole of a long log.
    for some in live.chunks(1024) {
        let _t = lock();
        for &r in some {
            put(r, disk, true);
        }
    }
}

/// Sets mode, owner and/or group of file `path` (with identity `id`): updates the
/// table and appends the record to the log of the root that contains the path.
pub fn define(path: &Path, id: u64, mode: Option<u32>, uid: Option<u32>, gid: Option<u32>) {
    let disk = root_of(&mut ROOTS.lock().expect("roots"), path).map_or(0, |r| r.disk);
    let reg = {
        let _t = lock();
        let mut r = known(id).unwrap_or(Reg {
            id,
            mode: 0,
            uid: 0,
            gid: 0,
            flags: 0,
        });
        if let Some(m) = mode {
            (r.mode, r.flags) = (m, r.flags | HAS_MODE);
        }
        if let Some(u) = uid {
            (r.uid, r.flags) = (u, r.flags | HAS_UID);
        }
        if let Some(g) = gid {
            (r.gid, r.flags) = (g, r.flags | HAS_GID);
        }
        put(r, disk, false);
        r
    };
    let mut rs = ROOTS.lock().expect("roots");
    let Some(root) = root_of(&mut rs, path) else {
        return;
    };
    let self_pid = std::process::id();
    if root.file.as_ref().is_none_or(|(p, _)| *p != self_pid) {
        let mut how = OpenOptions::new();
        let log = open_log(&root.stream, how.append(true).create(true));
        root.file = Some((self_pid, log.ok()));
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

    fn reg(id: u64, mode: u32) -> Reg {
        Reg {
            id,
            mode,
            uid: 0,
            gid: 0,
            flags: HAS_MODE,
        }
    }

    #[test]
    fn only_the_mode_of_a_file_closes_no_folder() {
        assert!(!of_a_folder(&reg(1, 0o100600)));
        assert!(of_a_folder(&reg(1, 0o040700)));
        let owner = Reg {
            flags: HAS_UID,
            ..reg(1, 0)
        };
        assert!(of_a_folder(&owner));
    }

    fn bytes(log: &[Reg]) -> Vec<u8> {
        log.iter().flat_map(Reg::encode).collect()
    }

    #[test]
    fn a_reused_file_record_drops_the_deleted_file() {
        let old = (1 << 48) | 40;
        let new = (2 << 48) | 40;
        let other = (1 << 48) | 41;
        let log = bytes(&[reg(old, 1), reg(other, 2), reg(new, 3), reg(other, 4)]);
        assert_eq!(live(&log, true), [reg(new, 3), reg(other, 4)]);
        assert_eq!(live(&log, false), [reg(old, 1), reg(new, 3), reg(other, 4)]);
    }

    /// The modes in the table; the files of one test have record numbers of their own.
    fn mode(id: u64) -> Option<u32> {
        query(id).map(|r| r.mode)
    }

    #[test]
    fn the_table_holds_one_file_of_each_record() {
        let at = |times: u64| times << 48 | 0x7001_0000_0000;
        let put = |r, disk, old| {
            let _t = lock();
            put(r, disk, old);
        };
        put(reg(at(5), 1), 9, false);
        put(reg(at(6), 2), 9, false);
        assert_eq!([mode(at(5)), mode(at(6))], [None, Some(2)]);
        // The same number on another disk is another file.
        put(reg(at(4), 3), 8, false);
        put(reg(at(3), 4), 0, false);
        assert_eq!(
            [mode(at(6)), mode(at(4)), mode(at(3))],
            [Some(2), Some(3), Some(4)]
        );
        // A log does not take back what was done since, nor bring a deleted file back.
        put(reg(at(6), 5), 9, true);
        put(reg(at(2), 5), 9, true);
        assert_eq!([mode(at(6)), mode(at(2))], [Some(2), None]);
        // But it may tell of a later file.
        put(reg(at(7), 6), 9, true);
        assert_eq!([mode(at(6)), mode(at(7))], [None, Some(6)]);
    }

    #[test]
    fn a_new_file_costs_the_same_among_many() {
        const N: u64 = 200_000;
        // In no order, as the logs of two folders of one disk.
        let id = |i: u64| 1 << 48 | 0x7002_0000_0000 | (i * 7919 % N);
        let since = Instant::now();
        for i in 0..N {
            let _t = lock();
            put(reg(id(i), i as u32), 7, false);
        }
        let took = since.elapsed();
        assert!((0..N).all(|i| mode(id(i)) == Some(i as u32)));
        // In order, each one moved a megabyte or two of the others.
        assert!(took < Duration::from_secs(5), "{took:?}");
    }

    #[test]
    fn a_log_is_tidied_when_nobody_writes_to_it() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("target/perm-tidy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("folder");
        let here = || open_folder(&dir);
        let id = |name: &str| {
            let f = File::create(dir.join(name)).expect("file");
            super::super::disk::read_stat(&f).expect("identity").1
        };
        let (kept, gone) = (id("kept"), id("gone"));
        std::fs::remove_file(dir.join("gone")).expect("delete");
        let mut log = vec![reg(kept, 0o600), reg(gone, 0o600)];
        // One file made again and again, and its last one.
        log.extend((1..=MANY as u64).map(|t| reg((t & 0xFFF) << 48 | 0x7003_0000_0000, 1)));
        let log = bytes(&log);
        assert!(untidy(&log) && !untidy(&log[..MANY * SIZE]));
        let stream = PathBuf::from(format!("{}{STREAM}", dir.display()));
        std::fs::write(&stream, &log).expect("log");

        let mut live = live(&log, true);
        assert_eq!(live.len(), 3);
        assert_eq!(drop_gone(&here(), &mut live, 0), 0);
        assert_eq!(live, [reg(kept, 0o600)]);
        // From the last one on: the others are not looked at.
        let mut rest = [reg(gone, 1), reg(gone, 2)].to_vec();
        assert_eq!(drop_gone(&here(), &mut rest, 1), 0);
        assert_eq!(rest, [reg(gone, 1)]);

        let writer = open_log(&stream, OpenOptions::new().append(true)).expect("writer");
        assert!(tidy(&stream, &log, &live, 0).is_err());
        assert_eq!(std::fs::read(&stream).expect("log"), log);
        drop(writer);
        tidy(&stream, &log, &live, 0).expect("nobody has it");
        let now = std::fs::read(&stream).expect("log");
        assert_eq!(now.len(), 2 * SIZE);
        assert_eq!((super::live(&now, true), tidied(&now)), (live, (1, 0)));
        assert!(!untidy(&now));
        // One that was not finished goes on at the next start.
        tidy(&stream, &now, &[reg(kept, 1), reg(gone, 1)], 1).expect("nobody has it");
        let now = std::fs::read(&stream).expect("log");
        assert!(untidy(&now) && tidied(&now) == (2, 1));
        std::fs::remove_dir_all(&dir).expect("remove");
    }

    fn open_folder(dir: &Path) -> File {
        let mut how = OpenOptions::new();
        how.access_mode(0).custom_flags(BACKUP_SEMANTICS);
        how.open(dir).expect("folder")
    }

    #[test]
    fn the_project_folder_is_on_a_file_system_that_numbers_records() {
        assert_ne!(disk_of(&open_folder(Path::new("."))), 0);
    }
}
