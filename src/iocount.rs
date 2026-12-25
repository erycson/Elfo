//! What `/proc/<pid>/io` counts, as task_io_accounting does: the calls that read and write and the
//! bytes they moved. `read_bytes` and `write_bytes` are those moved from and to files on disk,
//! through the Windows cache.

use crate::files::{self, Fd};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// rchar, wchar, syscr, syscw, read_bytes, write_bytes.
static COUNTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
const RCHAR: usize = 0;
const WCHAR: usize = 1;
const SYSCR: usize = 2;
const SYSCW: usize = 3;
const READ_BYTES: usize = 4;
const WRITE_BYTES: usize = 5;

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
    for (fd, chars, calls, bytes) in [
        (from, RCHAR, SYSCR, READ_BYTES),
        (to, WCHAR, SYSCW, WRITE_BYTES),
    ] {
        if let Some(fd) = fd {
            COUNTS[chars].fetch_add(n, Relaxed);
            COUNTS[calls].fetch_add(1, Relaxed);
            if on_disk(fd) {
                COUNTS[bytes].fetch_add(n, Relaxed);
            }
        }
    }
}

/// A forked process starts its own counts.
pub fn in_child() {
    for c in &COUNTS {
        c.store(0, Relaxed);
    }
}

pub fn text() -> String {
    let c = |i: usize| COUNTS[i].load(Relaxed);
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
