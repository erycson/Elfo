//! Linux native AIO (io_setup and friends). Each request runs when it is submitted; its
//! completion waits in the context until io_getevents collects it.

use super::errno::{EAGAIN, EBADF, EFAULT, EINTR, EINVAL};
use super::{fs, io};
use crate::{mem, signals, threads};
use std::collections::{HashMap, VecDeque};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use windows_sys::Win32::System::Threading::{CreateEventW, ResetEvent, SetEvent};

const ESPIPE: i64 = 29;
/// Completion ring the kernel maps; libaio reads its magic (zero here: it then uses the syscall).
const RING: u64 = 4096;
/// /proc/sys/fs/aio-max-nr.
const MAX_EVENTS: u64 = 65536;

#[derive(Clone, Copy)]
struct Event {
    data: u64,
    obj: u64,
    res: i64,
}

struct Context {
    /// Process that created it: a context does not cross a fork.
    pid: u32,
    size: u64,
    done: VecDeque<Event>,
    /// Set when a completion arrives (or the context ends). One per context: programs such as
    /// InnoDB give each I/O thread its own, and a completion must not wake the others.
    wake: Arc<OwnedHandle>,
}

fn set(wake: &OwnedHandle) {
    // SAFETY: an open event.
    unsafe { SetEvent(wake.as_raw_handle()) };
}

static CONTEXTS: Mutex<Option<HashMap<u64, Context>>> = Mutex::new(None);

fn lock() -> MutexGuard<'static, Option<HashMap<u64, Context>>> {
    CONTEXTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn mine(list: &mut Option<HashMap<u64, Context>>, id: u64) -> Result<&mut Context, i64> {
    list.as_mut()
        .and_then(|l| l.get_mut(&id))
        .filter(|c| c.pid == std::process::id())
        .ok_or(-EINVAL)
}

pub fn setup(events: u64, out: u64) -> i64 {
    if out == 0 {
        return -EFAULT;
    }
    // SAFETY: the guest's aio_context_t.
    if events == 0 || unsafe { mem::read(out, 8) } != 0 {
        return -EINVAL;
    }
    if events > MAX_EVENTS {
        return -EAGAIN;
    }
    const RW: u64 = 3;
    const PRIVATE_ANONYMOUS: u64 = 0x22;
    let id = crate::mm::mmap(0, RING, RW, PRIVATE_ANONYMOUS, u64::MAX, 0);
    if id < 0 {
        return id;
    }
    // SAFETY: anonymous manual-reset event.
    let wake = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
    if wake.is_null() {
        crate::mm::munmap(id as u64, RING);
        return -EAGAIN;
    }
    let context = Context {
        pid: std::process::id(),
        size: events,
        done: VecDeque::new(),
        // SAFETY: just created; owned by the context alone.
        wake: Arc::new(unsafe { OwnedHandle::from_raw_handle(wake) }),
    };
    if let Some(old) = lock().get_or_insert_default().insert(id as u64, context) {
        // Inherited through a fork: its handle number means something else here.
        std::mem::forget(old);
    }
    // SAFETY: the guest's aio_context_t.
    unsafe { mem::write(out, 8, id as u64) };
    0
}

pub fn destroy(id: u64) -> i64 {
    {
        let mut list = lock();
        if let Err(e) = mine(&mut list, id) {
            return e;
        }
        if let Some(c) = list.as_mut().and_then(|l| l.remove(&id)) {
            set(&c.wake);
        }
    }
    crate::mm::munmap(id, RING);
    0
}

pub fn submit(id: u64, n: u64, list: u64) -> i64 {
    if n > 0 && list == 0 {
        return -EFAULT;
    }
    let room = match mine(&mut lock(), id) {
        Ok(c) => c.size.saturating_sub(c.done.len() as u64),
        Err(e) => return e,
    };
    let mut accepted = 0;
    while accepted < n {
        if accepted >= room {
            return if accepted == 0 {
                -EAGAIN
            } else {
                accepted as i64
            };
        }
        // SAFETY: the guest's array of n iocb pointers.
        let iocb = unsafe { mem::read(list + 8 * accepted, 8) };
        match run(id, iocb) {
            Ok(()) => accepted += 1,
            Err(e) if accepted == 0 => return e,
            Err(_) => break,
        }
    }
    accepted as i64
}

/// Runs one struct iocb (64 bytes) and queues its completion.
fn run(id: u64, iocb: u64) -> Result<(), i64> {
    const PREAD: u64 = 0;
    const PWRITE: u64 = 1;
    const FSYNC: u64 = 2;
    const FDSYNC: u64 = 3;
    const NOOP: u64 = 6;
    const PREADV: u64 = 7;
    const PWRITEV: u64 = 8;
    const RESFD: u64 = 1;
    if iocb == 0 {
        return Err(-EFAULT);
    }
    // SAFETY: the guest's struct iocb.
    let field = |at: u64, len: usize| unsafe { mem::read(iocb + at, len) };
    let (data, op, fd) = (field(0, 8), field(16, 2), field(20, 4));
    let (buf, len, off) = (field(24, 8), field(32, 8), field(40, 8));
    let (flags, notify) = (field(56, 4), field(60, 4));
    crate::files::getfl(fd).map_err(|_| -EBADF)?;
    let res = match op {
        PREAD => transfer(fd, buf, len, off, false),
        PWRITE => transfer(fd, buf, len, off, true),
        PREADV => vector(fd, buf, len, off, false),
        PWRITEV => vector(fd, buf, len, off, true),
        FSYNC | FDSYNC => crate::files::fsync(fd, op == FDSYNC),
        NOOP => 0,
        _ => return Err(-EINVAL),
    };
    if let Ok(c) = mine(&mut lock(), id) {
        c.done.push_back(Event {
            data,
            obj: iocb,
            res,
        });
        set(&c.wake);
    }
    if flags & RESFD != 0 {
        crate::files::write(notify, &1u64.to_le_bytes());
    }
    Ok(())
}

fn transfer(fd: u64, buf: u64, len: u64, off: u64, write: bool) -> i64 {
    let r = if write {
        fs::pwrite64(fd, buf, len, off)
    } else {
        fs::pread64(fd, buf, len, off)
    };
    if r != -ESPIPE {
        return r;
    }
    // A stream has no position.
    if write {
        io::write(fd, buf, len)
    } else {
        fs::read(fd, buf, len)
    }
}

fn vector(fd: u64, iov: u64, count: u64, off: u64, write: bool) -> i64 {
    let mut total = 0u64;
    for i in 0..count.min(1024) {
        // SAFETY: the guest's array of struct iovec.
        let (base, len) = unsafe { (mem::read(iov + 16 * i, 8), mem::read(iov + 16 * i + 8, 8)) };
        let r = transfer(fd, base, len, off.wrapping_add(total), write);
        if r < 0 {
            return if total == 0 { r } else { total as i64 };
        }
        total += r as u64;
        if (r as u64) < len {
            break;
        }
    }
    total as i64
}

pub fn get_events(id: u64, min: u64, max: u64, out: u64, timeout: u64) -> i64 {
    if min > max {
        return -EINVAL;
    }
    let deadline = (timeout != 0).then(|| {
        // SAFETY: the guest's struct timespec.
        let (s, n) = unsafe { (mem::read(timeout, 8), mem::read(timeout + 8, 8)) };
        Instant::now() + Duration::new(s, n.min(999_999_999) as u32)
    });
    let mut taken = 0;
    loop {
        let (wake, step) = {
            let mut list = lock();
            let c = match mine(&mut list, id) {
                Ok(c) => c,
                Err(e) => return e,
            };
            while taken < max {
                let Some(e) = c.done.pop_front() else { break };
                let at = out + 32 * taken;
                // SAFETY: the guest's array of struct io_event (32 bytes each).
                unsafe {
                    mem::write(at, 8, e.data);
                    mem::write(at + 8, 8, e.obj);
                    mem::write(at + 16, 8, e.res as u64);
                    mem::write(at + 24, 8, 0);
                }
                taken += 1;
            }
            let now = Instant::now();
            if taken >= min || deadline.is_some_and(|d| now >= d) {
                return taken as i64;
            }
            // Reset with the lock held, so that no completion is lost.
            // SAFETY: an open event.
            unsafe { ResetEvent(c.wake.as_raw_handle()) };
            let step = Duration::from_millis(10);
            (
                Arc::clone(&c.wake),
                deadline.map_or(step, |d| step.min(d - now)),
            )
        };
        signals::sleep_or(step, &[wake.as_raw_handle()]);
        if signals::delivery() || threads::dying() {
            return if taken > 0 { taken as i64 } else { -EINTR };
        }
    }
}

/// io_cancel: a request is already complete by the time it can be cancelled.
pub fn cancel(id: u64) -> i64 {
    match mine(&mut lock(), id) {
        Ok(_) => -EINVAL,
        Err(e) => e,
    }
}
