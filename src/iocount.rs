//! What `/proc/<pid>/io` counts, as task_io_accounting does: the calls that read and write and the
//! bytes they moved. `read_bytes` and `write_bytes` are those moved from and to files on disk,
//! through the Windows cache. A child adds its own when it is waited for, with its CPU times and
//! the most memory it had (`wait_task_zombie`), so they are where the processes share them.

use crate::files::{self, Fd};
use crate::tree::{self, USED};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Without a tree: rchar, wchar, syscr, syscw, read_bytes, write_bytes, and of the children the
/// user and kernel times, in units of 100 ns, and the greatest memory, in bytes.
static ALONE: [AtomicU64; USED] = [const { AtomicU64::new(0) }; USED];
const RCHAR: usize = 0;
const WCHAR: usize = 1;
const SYSCR: usize = 2;
const SYSCW: usize = 3;
const READ_BYTES: usize = 4;
const WRITE_BYTES: usize = 5;
const USER: usize = 6;
const KERNEL: usize = 7;
const MEMORY: usize = 8;

fn counts() -> &'static [AtomicU64; USED] {
    tree::used().unwrap_or(&ALONE)
}

/// Counts call `nr`, which returned `ret`. Socket calls such as `recv` are not counted, as Linux
/// does not count them.
pub fn count(nr: u64, a: &[u64; 6], ret: i64) {
    // The descriptors read from and written to.
    let (from, to) = match nr {
        // read, pread64, readv, preadv and preadv2.
        0 | 17 | 19 | 295 | 327 => (Some(a[0]), None),
        // write, pwrite64, writev, pwritev and pwritev2.
        1 | 18 | 20 | 296 | 328 => (None, Some(a[0])),
        // sendfile and copy_file_range.
        40 => (Some(a[1]), Some(a[0])),
        326 => (Some(a[0]), Some(a[2])),
        _ => return,
    };
    // Refused before the file is looked at (EBADF, EFAULT, EINVAL), or to be done again.
    if matches!(ret, -9 | -14 | -22 | -512) {
        return;
    }
    let n = u64::try_from(ret).unwrap_or(0);
    let on_disk = |fd| n != 0 && files::with_fd(fd, |e| matches!(e, Fd::File { .. })) == Ok(true);
    let counts = counts();
    for (fd, chars, calls, bytes) in [
        (from, RCHAR, SYSCR, READ_BYTES),
        (to, WCHAR, SYSCW, WRITE_BYTES),
    ] {
        if let Some(fd) = fd {
            counts[chars].fetch_add(n, Relaxed);
            counts[calls].fetch_add(1, Relaxed);
            if on_disk(fd) {
                counts[bytes].fetch_add(n, Relaxed);
            }
        }
    }
}

/// A child that was waited for used `life` and, by itself, those times and that memory.
pub fn waited_for(life: [u64; USED], times: (u64, u64), memory: u64) {
    let counts = counts();
    for i in RCHAR..=WRITE_BYTES {
        counts[i].fetch_add(life[i], Relaxed);
    }
    counts[USER].fetch_add(life[USER] + times.0, Relaxed);
    counts[KERNEL].fetch_add(life[KERNEL] + times.1, Relaxed);
    counts[MEMORY].fetch_max(life[MEMORY].max(memory), Relaxed);
}

/// The user and kernel times of the children, in units of 100 ns, and the greatest memory of one.
pub fn children(used: &[u64; USED]) -> (u64, u64, u64) {
    (used[USER], used[KERNEL], used[MEMORY])
}

/// What this process used.
pub fn own() -> [u64; USED] {
    counts().each_ref().map(|n| n.load(Relaxed))
}

pub fn text() -> String {
    let own = own();
    let c = |i: usize| own[i];
    // Nothing that was counted is ever taken back: the bytes are handed to Windows as written.
    format!(
        "rchar: {}\nwchar: {}\nsyscr: {}\nsyscw: {}\nread_bytes: {}\nwrite_bytes: {}\ncancelled_write_bytes: 0\n",
        c(RCHAR),
        c(WCHAR),
        c(SYSCR),
        c(SYSCW),
        c(READ_BYTES),
        c(WRITE_BYTES)
    )
}
