//! SysV IPC: shared memory, semaphores and message queues. Windows has nothing
//! of the kind between processes, so the registry (key, id, object) and the objects themselves live in
//! the tree's common memory. Shared memory is a RAM file mapped into each
//! process; semaphores and queues wait in a short loop, like the FIFO.

use crate::files::fifo;
use crate::mem;
use crate::mm;
use crate::ram::{RamNode, common};
use crate::shape::{shapes, shared};
use crate::sys::errno::*;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Keys of the bells (see `bell`) of semaphore sets and message queues.
const SEM_BELL: u64 = 1 << 56;
const MSG_BELL: u64 = 2 << 56;
const MQ_BELL: u64 = 3 << 56;
/// `si_code` of the signal `mq_notify` asked for.
const SI_MESGQ: i32 = -3;

const IPC_CREAT: u64 = 0o1000;
const IPC_EXCL: u64 = 0o2000;
const IPC_NOWAIT: u64 = 0o4000;
const IPC_RMID: u64 = 0;
const IPC_SET: u64 = 1;
const IPC_STAT: u64 = 2;
const SHM_RDONLY: u64 = 0o10000;
const SHM_RND: u64 = 0o20000;
const SEM_UNDO: i16 = 0x1000;
const MSG_NOERROR: u64 = 0o10000;
const MSG_EXCEPT: u64 = 0o20000;
const PAGE: u64 = 4096;
/// Linux limits (`SEMMSL`, `SEMOPM`, `MSGMAX`, `MSGMNB`, `SHMMNI`).
const SEMMSL: u64 = 32000;
const SEMOPM: u64 = 500;
const MSGMAX: u64 = 8192;
const MSGMNB: u64 = 16384;
const IDS_MAX: usize = 4096;

const SHM: u32 = 0;
const WITHOUT: u32 = 1;
const MSG: u32 = 2;
const MQ: u32 = 3;

#[repr(C)]
#[derive(Clone, Copy)]
struct Ent {
    kind: u32,
    id: u32,
    key: i64,
    /// Address of the object: the RAM file, the semaphores or the queue.
    data: u64,
    /// Size of the segment or number of semaphores.
    n: u64,
    mode: u32,
    /// Removed with `IPC_RMID`, but still attached by whoever uses it (shared memory only).
    dest: u32,
    creator: u32,
    last: u32,
    ctime: u64,
    atime: u64,
    dtime: u64,
    /// The IPC namespace it belongs to (0 = the initial one).
    ns: u32,
    _p: u32,
}
shared!(Ent {
    kind,
    id,
    key,
    data,
    n,
    mode,
    dest,
    creator,
    last,
    ctime,
    atime,
    dtime,
    ns,
    _p
});

#[repr(C)]
struct Reg {
    next: u32,
    /// Last namespace created by `unshare`.
    next_ns: u32,
    entries: common::Vector,
}
shared!(Reg {
    next,
    next_ns,
    entries
});

/// Host or domain name; `defined == 0` is the default.
#[repr(C)]
#[derive(Clone, Copy)]
struct Name {
    defined: u32,
    len: u32,
    b: [u8; 65],
}
shared!(Name { defined, len, b });

/// The IPC namespace of this process; the child inherits it.
static IPC_NS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// This process's own hostname and domain, after `unshare(CLONE_NEWUTS)`.
static UTS_LOCAL: Mutex<Option<[Name; 2]>> = Mutex::new(None);

/// Tells that UTS namespace apart; 0 is the container's.
static UTS_NS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// The numbers of the IPC and UTS namespaces this process unshared; 0 is the container's.
pub fn ipc_namespace() -> u32 {
    ns()
}

pub fn uts_namespace() -> u32 {
    UTS_NS.load(std::sync::atomic::Ordering::Relaxed)
}

fn ns() -> u32 {
    IPC_NS.load(std::sync::atomic::Ordering::Relaxed)
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Without {
    val: u32,
    pid: u32,
    ncnt: u32,
    zcnt: u32,
}
shared!(Without {
    val,
    pid,
    ncnt,
    zcnt
});

#[repr(C)]
struct Queue {
    bytes: u64,
    qbytes: u64,
    /// Addresses of the message blocks, from oldest to newest.
    msgs: common::Vector,
    stime: u64,
    rtime: u64,
    ctime: u64,
    lspid: u32,
    lrpid: u32,
}
shared!(Queue {
    bytes,
    qbytes,
    msgs,
    stime,
    rtime,
    ctime,
    lspid,
    lrpid
});

/// Header of a message; the text follows right after.
#[repr(C)]
struct Msg {
    kind: i64,
    len: u64,
}
shared!(Msg { kind, len });

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn self_pid() -> u32 {
    std::process::id()
}

fn reg() -> &'static mut Reg {
    let p = common::sysv_root();
    // SAFETY: header field; zero means "not created yet". With the lock held.
    unsafe {
        if *p == 0 {
            *p = common::sure(|| common::allocate_of::<Reg>(0));
        }
        &mut *(*p as *mut Reg)
    }
}

fn entries() -> &'static mut [Ent] {
    // SAFETY: the vector is of Ent; valid until the next insertion or removal.
    unsafe { reg().entries.slice::<Ent>() }
}

fn find(kind: u32, id: u64) -> Option<&'static mut Ent> {
    entries()
        .iter_mut()
        .find(|e| e.kind == kind && u64::from(e.id) == id && e.ns == ns())
}

fn remove(id: u32, kind: u32) {
    if let Some(i) = entries().iter().position(|e| e.kind == kind && e.id == id) {
        reg().entries.remove::<Ent>(i);
    }
}

/// Removed shared memory that nobody uses anymore goes away.
fn clear() {
    let dead: Vec<(u32, u64)> = entries()
        .iter()
        .filter(|e| e.kind == SHM && e.dest != 0 && RamNode::owners_external(e.data) == 0)
        .map(|e| (e.id, e.data))
        .collect();
    for (id, no) in dead {
        remove(id, SHM);
        RamNode::release_in_flight(no);
    }
}

/// `shmget`, `semget`, `msgget`: finds or creates the key's object.
fn get(
    kind: u32,
    key: i32,
    flags: u64,
    check: impl Fn(&Ent) -> Result<(), i64>,
    create: impl FnOnce() -> Result<(u64, u64), i64>,
) -> i64 {
    let _t = common::lock();
    clear();
    if key != 0 {
        let found = entries()
            .iter()
            .find(|e| e.kind == kind && e.key == i64::from(key) && e.dest == 0 && e.ns == ns());
        if let Some(e) = found {
            if flags & IPC_CREAT != 0 && flags & IPC_EXCL != 0 {
                return -EEXIST;
            }
            return check(e).map_or_else(|e| e, |()| i64::from(e.id));
        }
        if flags & IPC_CREAT == 0 {
            return -ENOENT;
        }
    }
    if entries().len() >= IDS_MAX {
        return -ENOSPC;
    }
    let (data, n) = match create() {
        Ok(v) => v,
        Err(e) => return e,
    };
    let r = reg();
    let id = r.next;
    r.next += 1;
    let e = Ent {
        kind,
        id,
        key: i64::from(key),
        data,
        n,
        mode: (flags & 0o777) as u32,
        dest: 0,
        creator: self_pid(),
        last: 0,
        ctime: now(),
        atime: 0,
        dtime: 0,
        ns: ns(),
        _p: 0,
    };
    if r.entries.push(e).is_none() {
        return -ENOMEM;
    }
    i64::from(id)
}

/// Writes the `ipc_perm` (48 bytes) at the start of `p`.
fn perm(p: &mut [u8], e: &Ent) {
    p[0..4].copy_from_slice(&(e.key as i32).to_le_bytes());
    // uid, gid, cuid and cgid: the guest is root.
    p[20..24].copy_from_slice(&(e.mode | if e.dest != 0 { 0o1000 } else { 0 }).to_le_bytes());
    p[24..26].copy_from_slice(&(e.id as u16).to_le_bytes());
}

fn write_u64(p: &mut [u8], off: usize, v: u64) {
    p[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

fn write_u32(p: &mut [u8], off: usize, v: u32) {
    p[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

// ---- shared memory ----

pub fn shmget(key: u64, size: u64, flags: u64) -> i64 {
    get(
        SHM,
        key as i32,
        flags,
        |e| if size > e.n { Err(-EINVAL) } else { Ok(()) },
        || {
            if size == 0 {
                return Err(-EINVAL);
            }
            let len = size.div_ceil(PAGE) * PAGE;
            let node = RamNode::new()?;
            node.set_len(len)?;
            Ok((node.in_flight(), size))
        },
    )
}

pub fn shmat(id: u64, addr: u64, flags: u64) -> i64 {
    let (no, size, key) = {
        let _t = common::lock();
        clear();
        let Some(e) = find(SHM, id) else {
            return -EINVAL;
        };
        e.atime = now();
        e.last = self_pid();
        (e.data, e.n, e.key as u32)
    };
    let hint = if flags & SHM_RND != 0 {
        addr & !(PAGE - 1)
    } else {
        addr
    };
    let prot = if flags & SHM_RDONLY != 0 { 1 } else { 3 };
    let node = RamNode::safe(no);
    mm::map_ram(&node, size, prot, hint, key).map_or_else(|e| e, |a| a as i64)
}

/// The size of a segment, for the X server's MIT-SHM.
pub fn shm_size(id: u64) -> Option<u64> {
    let _t = common::lock();
    clear();
    find(SHM, id).map(|e| e.n)
}

pub fn shmdt(addr: u64) -> i64 {
    let r = mm::unmap_shm(addr);
    if r == 0 {
        let _t = common::lock();
        clear();
    }
    r
}

pub fn shmctl(id: u64, cmd: u64, buf: u64) -> i64 {
    let _t = common::lock();
    clear();
    let Some(e) = find(SHM, id) else {
        return -EINVAL;
    };
    match cmd & 0xff {
        IPC_STAT => {
            if buf == 0 {
                return -EFAULT;
            }
            // SAFETY: the guest's 112-byte struct shmid64_ds.
            let p = unsafe { mem::slice_mut(buf, 112) };
            p.fill(0);
            perm(p, e);
            write_u64(p, 48, e.n);
            write_u64(p, 56, e.atime);
            write_u64(p, 64, e.dtime);
            write_u64(p, 72, e.ctime);
            write_u32(p, 80, e.creator);
            write_u32(p, 84, e.last);
            write_u64(p, 88, RamNode::owners_external(e.data) as u64);
            0
        }
        IPC_SET => {
            if buf == 0 {
                return -EFAULT;
            }
            // SAFETY: the guest's struct shmid64_ds; the mode is in perm.mode.
            e.mode = (unsafe { mem::read(buf + 20, 4) } & 0o777) as u32;
            e.ctime = now();
            0
        }
        IPC_RMID => {
            e.dest = 1;
            e.dtime = now();
            clear();
            0
        }
        // SHM_LOCK and SHM_UNLOCK: memory does not go to swap.
        11 | 12 => 0,
        _ => -EINVAL,
    }
}

// ---- semaphores ----

fn sems(e: &Ent) -> &'static mut [Without] {
    // SAFETY: block of `n` semaphores, allocated in `semget`.
    unsafe { std::slice::from_raw_parts_mut(e.data as *mut Without, e.n as usize) }
}

pub fn semget(key: u64, n: u64, flags: u64) -> i64 {
    get(
        WITHOUT,
        key as i32,
        flags,
        |e| if n > e.n { Err(-EINVAL) } else { Ok(()) },
        || {
            if n == 0 || n > SEMMSL {
                return Err(-EINVAL);
            }
            let a = common::allocate_row::<Without>(0, n as usize).ok_or(-ENOMEM)?;
            Ok((a, n))
        },
    )
}

fn bring_down_without(e: Ent) {
    common::release_row::<Without>(e.data, e.n as usize);
    remove(e.id, WITHOUT);
}

/// This process's `SEM_UNDO` adjustments: (id, semaphore, sum).
static UNDO: Mutex<Vec<(u32, u16, i32)>> = Mutex::new(Vec::new());

#[derive(Clone, Copy)]
struct Op {
    num: u16,
    op: i16,
    flg: i16,
}

fn read_ops(sops: u64, n: u64) -> Vec<Op> {
    // SAFETY: the guest's vector of struct sembuf (6 bytes).
    let b = unsafe { mem::slice(sops, n as usize * 6) };
    b.as_chunks::<6>()
        .0
        .iter()
        .map(|c| Op {
            num: u16::from_le_bytes([c[0], c[1]]),
            op: i16::from_le_bytes([c[2], c[3]]),
            flg: i16::from_le_bytes([c[4], c[5]]),
        })
        .collect()
}

/// Tries the set of operations at once: `Some` with the result, or `None` if it has to wait.
fn try_ops(id: u64, ops: &[Op]) -> Option<i64> {
    let Some(e) = find(WITHOUT, id) else {
        return Some(-EIDRM);
    };
    let s = sems(e);
    let mut new: Vec<i64> = s.iter().map(|x| i64::from(x.val)).collect();
    let mut wait = false;
    for o in ops {
        let v = &mut new[usize::from(o.num)];
        match o.op.cmp(&0) {
            std::cmp::Ordering::Greater => {
                *v += i64::from(o.op);
                if *v > 32767 {
                    return Some(-ERANGE);
                }
            }
            std::cmp::Ordering::Equal => wait |= *v != 0,
            std::cmp::Ordering::Less => {
                *v += i64::from(o.op);
                wait |= *v < 0;
            }
        }
    }
    if wait {
        if ops.iter().any(|o| o.flg & IPC_NOWAIT as i16 != 0) {
            return Some(-EAGAIN);
        }
        return None;
    }
    for (x, v) in s.iter_mut().zip(new) {
        x.val = v as u32;
    }
    for o in ops {
        s[usize::from(o.num)].pid = self_pid();
        if o.flg & SEM_UNDO != 0 {
            let mut d = UNDO.lock().expect("undo");
            let adjustment = -i32::from(o.op);
            match d.iter_mut().find(|x| x.0 == e.id && x.1 == o.num) {
                Some(x) => x.2 += adjustment,
                None => d.push((e.id, o.num, adjustment)),
            }
        }
    }
    e.atime = now();
    Some(0)
}

pub fn semtimedop(id: u64, sops: u64, n: u64, ts: u64) -> i64 {
    if n == 0 {
        return -EINVAL;
    }
    if n > SEMOPM {
        return -E2BIG;
    }
    if sops == 0 {
        return -EFAULT;
    }
    let ops = read_ops(sops, n);
    let deadline = if ts == 0 {
        None
    } else {
        // SAFETY: the guest's struct timespec.
        let (s, ns) = unsafe { (mem::read(ts, 8), mem::read(ts + 8, 8)) };
        if ns >= 1_000_000_000 {
            return -EINVAL;
        }
        Some(Instant::now() + Duration::new(s, ns as u32))
    };
    {
        let _t = common::lock();
        let Some(e) = find(WITHOUT, id) else {
            return -EINVAL;
        };
        if ops.iter().any(|o| u64::from(o.num) >= e.n) {
            return -EFBIG;
        }
        // Whoever waits shows up in the GETNCNT and GETZCNT counts.
        let s = sems(e);
        for o in &ops {
            match o.op.cmp(&0) {
                std::cmp::Ordering::Less => s[usize::from(o.num)].ncnt += 1,
                std::cmp::Ordering::Equal => s[usize::from(o.num)].zcnt += 1,
                std::cmp::Ordering::Greater => {}
            }
        }
    }
    let r = fifo::wait(false, Some(SEM_BELL | id), || {
        if let Some(r) = try_ops(id, &ops) {
            return Some(r);
        }
        deadline.filter(|p| Instant::now() >= *p).map(|_| -EAGAIN)
    });
    let _t = common::lock();
    if let Some(e) = find(WITHOUT, id) {
        let s = sems(e);
        for o in &ops {
            let x = &mut s[usize::from(o.num)];
            match o.op.cmp(&0) {
                std::cmp::Ordering::Less => x.ncnt = x.ncnt.saturating_sub(1),
                std::cmp::Ordering::Equal => x.zcnt = x.zcnt.saturating_sub(1),
                std::cmp::Ordering::Greater => {}
            }
        }
    }
    r
}

pub fn semop(id: u64, sops: u64, n: u64) -> i64 {
    semtimedop(id, sops, n, 0)
}

pub fn semctl(id: u64, num: u64, cmd: u64, arg: u64) -> i64 {
    let _t = common::lock();
    let Some(e) = find(WITHOUT, id) else {
        return -EINVAL;
    };
    let ec = *e;
    let s = sems(e);
    let item = |s: &'static mut [Without]| s.get_mut(num as usize).ok_or(-EINVAL);
    match cmd & 0xff {
        IPC_RMID => {
            bring_down_without(ec);
            0
        }
        IPC_STAT => {
            if arg == 0 {
                return -EFAULT;
            }
            // SAFETY: the guest's 104-byte struct semid64_ds.
            let p = unsafe { mem::slice_mut(arg, 104) };
            p.fill(0);
            perm(p, &ec);
            write_u64(p, 48, ec.atime);
            write_u64(p, 64, ec.ctime);
            write_u64(p, 80, ec.n);
            0
        }
        IPC_SET => {
            if arg == 0 {
                return -EFAULT;
            }
            // SAFETY: the guest's struct semid64_ds.
            e.mode = (unsafe { mem::read(arg + 20, 4) } & 0o777) as u32;
            e.ctime = now();
            0
        }
        11 => item(s).map_or_else(|e| e, |x| i64::from(crate::tree::virt(x.pid))),
        12 => item(s).map_or_else(|e| e, |x| i64::from(x.val)),
        14 => item(s).map_or_else(|e| e, |x| i64::from(x.ncnt)),
        15 => item(s).map_or_else(|e| e, |x| i64::from(x.zcnt)),
        13 => {
            if arg == 0 {
                return -EFAULT;
            }
            // SAFETY: vector of u16 with one value per semaphore.
            let p = unsafe { mem::slice_mut(arg, s.len() * 2) };
            for (x, c) in s.iter().zip(p.as_chunks_mut::<2>().0) {
                *c = (x.val as u16).to_le_bytes();
            }
            0
        }
        16 => {
            if arg > 32767 {
                return -ERANGE;
            }
            match item(s) {
                Ok(x) => {
                    x.val = arg as u32;
                    // This semaphore's SEM_UNDO adjustment stops applying.
                    UNDO.lock()
                        .expect("undo")
                        .retain(|d| !(d.0 == ec.id && u64::from(d.1) == num));
                    e.ctime = now();
                    0
                }
                Err(e) => e,
            }
        }
        17 => {
            if arg == 0 {
                return -EFAULT;
            }
            // SAFETY: vector of u16 with one value per semaphore.
            let p = unsafe { mem::slice(arg, s.len() * 2) };
            if p.as_chunks::<2>()
                .0
                .iter()
                .any(|c| u16::from_le_bytes([c[0], c[1]]) > 32767)
            {
                return -ERANGE;
            }
            for (x, c) in s.iter_mut().zip(p.as_chunks::<2>().0) {
                x.val = u32::from(u16::from_le_bytes(*c));
            }
            UNDO.lock().expect("undo").retain(|d| d.0 != ec.id);
            e.ctime = now();
            0
        }
        _ => -EINVAL,
    }
}

/// On process exit: undoes what `SEM_UNDO` recorded.
pub fn end() {
    let d = std::mem::take(&mut *UNDO.lock().expect("undo"));
    if d.is_empty() {
        return;
    }
    let _t = common::lock();
    for (id, num, adjustment) in d {
        if let Some(e) = find(WITHOUT, u64::from(id))
            && let Some(x) = sems(e).get_mut(usize::from(num))
        {
            x.val = (i64::from(x.val) + i64::from(adjustment)).clamp(0, 32767) as u32;
        }
    }
}

/// In the fork's child the parent's adjustments do not apply.
pub fn in_child() {
    UNDO.lock().expect("undo").clear();
}

// ---- message queues ----

fn queue(e: &Ent) -> &'static mut Queue {
    // SAFETY: block allocated in `msgget`.
    unsafe { &mut *(e.data as *mut Queue) }
}

pub fn msgget(key: u64, flags: u64) -> i64 {
    get(
        MSG,
        key as i32,
        flags,
        |_| Ok(()),
        || {
            let a = common::allocate_of::<Queue>(0).ok_or(-ENOMEM)?;
            // SAFETY: zeroed, freshly allocated block.
            let f = unsafe { &mut *(a as *mut Queue) };
            f.qbytes = MSGMNB;
            f.ctime = now();
            Ok((a, 0))
        },
    )
}

fn bring_down_queue(e: Ent) {
    let f = queue(&e);
    // SAFETY: the vector is of message addresses.
    for &m in unsafe { f.msgs.slice::<u64>() }.iter() {
        // SAFETY: live message block.
        let len = unsafe { (*(m as *const Msg)).len } as usize;
        common::release_with::<Msg>(m, len);
    }
    f.msgs.release::<u64>();
    common::release_of::<Queue>(e.data);
    remove(e.id, MSG);
}

pub fn msgsnd(id: u64, msgp: u64, size: u64, flags: u64) -> i64 {
    if size > MSGMAX {
        return -EINVAL;
    }
    if msgp == 0 {
        return -EFAULT;
    }
    // SAFETY: the guest's struct msgbuf: type and `size` bytes of text.
    let kind = unsafe { mem::read(msgp, 8) } as i64;
    if kind <= 0 {
        return -EINVAL;
    }
    // SAFETY: the text follows right after the type.
    let text = unsafe { mem::slice(msgp + 8, size as usize) };
    fifo::wait(flags & IPC_NOWAIT != 0, Some(MSG_BELL | id), || {
        let Some(e) = find(MSG, id) else {
            return Some(-EIDRM);
        };
        let f = queue(e);
        if f.bytes + size > f.qbytes {
            return None;
        }
        let Some(m) = common::allocate_with::<Msg>(0, size as usize) else {
            return Some(-ENOMEM);
        };
        // SAFETY: freshly allocated block with room for the header and the text.
        unsafe {
            (*(m as *mut Msg)).kind = kind;
            (*(m as *mut Msg)).len = size;
            mem::slice_mut(m + size_of::<Msg>() as u64, size as usize).copy_from_slice(text);
        }
        if f.msgs.push(m).is_none() {
            common::release_with::<Msg>(m, size as usize);
            return Some(-ENOMEM);
        }
        f.bytes += size;
        f.stime = now();
        f.lspid = self_pid();
        Some(0)
    })
}

pub fn msgrcv(id: u64, msgp: u64, size: u64, kind: u64, flags: u64) -> i64 {
    let kind = kind as i64;
    if msgp == 0 {
        return -EFAULT;
    }
    fifo::wait(flags & IPC_NOWAIT != 0, Some(MSG_BELL | id), || {
        let Some(e) = find(MSG, id) else {
            return Some(-EIDRM);
        };
        let f = queue(e);
        // SAFETY: the vector is of message addresses.
        let list = unsafe { f.msgs.slice::<u64>() };
        let type_of = |a: u64| {
            // SAFETY: live message block.
            unsafe { (*(a as *const Msg)).kind }
        };
        let chosen = if kind == 0 {
            (!list.is_empty()).then_some(0)
        } else if kind > 0 {
            if flags & MSG_EXCEPT != 0 {
                list.iter().position(|&a| type_of(a) != kind)
            } else {
                list.iter().position(|&a| type_of(a) == kind)
            }
        } else {
            // The smallest type not exceeding |type|; the oldest breaks ties.
            let mut best: Option<usize> = None;
            for (i, &a) in list.iter().enumerate() {
                let t = type_of(a);
                if t <= -kind && best.is_none_or(|m| t < type_of(list[m])) {
                    best = Some(i);
                }
            }
            best
        };
        let Some(i) = chosen else {
            return if flags & IPC_NOWAIT != 0 {
                Some(-ENOMSG)
            } else {
                None
            };
        };
        let m = list[i];
        // SAFETY: live message block.
        let (t, len) = unsafe { ((*(m as *const Msg)).kind, (*(m as *const Msg)).len) };
        if len > size && flags & MSG_NOERROR == 0 {
            return Some(-E2BIG);
        }
        let n = len.min(size);
        // SAFETY: the guest provided room for the type and `size` bytes.
        unsafe {
            mem::write(msgp, 8, t as u64);
            mem::slice_mut(msgp + 8, n as usize)
                .copy_from_slice(mem::slice(m + size_of::<Msg>() as u64, n as usize));
        }
        f.msgs.remove::<u64>(i);
        f.bytes -= len;
        f.rtime = now();
        f.lrpid = self_pid();
        common::release_with::<Msg>(m, len as usize);
        Some(n as i64)
    })
}

pub fn msgctl(id: u64, cmd: u64, buf: u64) -> i64 {
    let _t = common::lock();
    let Some(e) = find(MSG, id) else {
        return -EINVAL;
    };
    let ec = *e;
    let f = queue(&ec);
    match cmd & 0xff {
        IPC_RMID => {
            bring_down_queue(ec);
            0
        }
        IPC_STAT => {
            if buf == 0 {
                return -EFAULT;
            }
            // SAFETY: the guest's 120-byte struct msqid64_ds.
            let p = unsafe { mem::slice_mut(buf, 120) };
            p.fill(0);
            perm(p, &ec);
            write_u64(p, 48, f.stime);
            write_u64(p, 56, f.rtime);
            write_u64(p, 64, f.ctime);
            write_u64(p, 72, f.bytes);
            write_u64(p, 80, f.msgs.len() as u64);
            write_u64(p, 88, f.qbytes);
            write_u32(p, 96, crate::tree::virt(f.lspid));
            write_u32(p, 100, crate::tree::virt(f.lrpid));
            0
        }
        IPC_SET => {
            if buf == 0 {
                return -EFAULT;
            }
            // SAFETY: the guest's struct msqid64_ds.
            let (mode, q) = unsafe { (mem::read(buf + 20, 4), mem::read(buf + 88, 8)) };
            e.mode = (mode & 0o777) as u32;
            f.qbytes = q;
            f.ctime = now();
            0
        }
        _ => -EINVAL,
    }
}

// ---- POSIX message queues ----
//
// The queues are in the bus, as a descriptor of one may go to another container (`SCM_RIGHTS`);
// the names stay in the IPC namespace's registry.

const NAME_MQ: usize = 256;

#[repr(C)]
struct Mq {
    /// The process of each descriptor open, in any container; 0 = in flight via `SCM_RIGHTS`.
    owners: common::Vector,
    /// The roots of the containers that have the name, and the IPC namespace they share (0 = the
    /// container's own).
    homes: common::Vector,
    space: u64,
    /// Nameless: goes away when the last descriptor closes.
    removida: u32,
    maxmsg: u64,
    msgsize: u64,
    /// Message blocks (priority in the type), from highest priority to lowest.
    msgs: common::Vector,
    /// Whoever requested `mq_notify` (pid 0 = nobody), its container and the signal
    /// (0 = `SIGEV_NONE`).
    warn_pid: u32,
    warn_root: u32,
    warn_signal: u32,
    /// The signal is due, and the process that asked raises it: it is of another container.
    fired: u32,
    /// `SIGEV_THREAD`: 1 registered, 2 fired and not yet delivered (the notification is a message of
    /// 32 bytes on a guest netlink socket, as in the kernel).
    warn_thread: u32,
    warn_fd: u32,
    cookie: [u8; 32],
    /// How many processes are waiting in `mq_receive`.
    waiting: u32,
    name_len: u32,
    name: [u8; NAME_MQ],
}
shared!(Mq {
    owners,
    homes,
    space,
    removida,
    maxmsg,
    msgsize,
    msgs,
    warn_pid,
    warn_root,
    warn_signal,
    fired,
    warn_thread,
    warn_fd,
    cookie,
    waiting,
    name_len,
    name,
});

/// What is kept in the common memory.
pub const KEPT: &[u64] = shapes!(Ent, Reg, [Name; 2], Without, Queue, Msg, Mq);

/// The queues this process has open, one entry per descriptor.
static MQ_LOCAL: Mutex<Vec<u64>> = Mutex::new(Vec::new());

fn mq(a: u64) -> &'static mut Mq {
    // SAFETY: block allocated in `open`, alive while held or named.
    unsafe { &mut *(a as *mut Mq) }
}

/// The tree's lock and that of the bus, where the queues are.
fn lock_mq() -> (common::Lock, common::BusLock) {
    (common::lock(), common::bus_lock())
}

fn queues() -> &'static mut common::Vector {
    // SAFETY: field of the bus; access with the lock.
    unsafe { &mut (*common::bus()).mqueues }
}

/// The number of the IPC namespace the container shares; 0 for its own.
fn space() -> u64 {
    common::ipc_namespace().map_or(0, |n| {
        n.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, c| {
            (h ^ u64::from(c)).wrapping_mul(0x0100_0000_01b3)
        })
    })
}

/// Removes one entry `pid` of the owners; whether there was one.
fn disown(m: &mut Mq, pid: u32) -> bool {
    // SAFETY: the vector is of u32.
    let i = unsafe { m.owners.slice::<u32>() }
        .iter()
        .position(|&p| p == pid);
    i.inspect(|&i| m.owners.remove::<u32>(i)).is_some()
}

/// Whether a descriptor of the queue is left, after dropping those of processes that died.
fn held(m: &mut Mq) -> bool {
    let mut i = m.owners.len();
    while i > 0 {
        i -= 1;
        // SAFETY: the vector is of u32, `i` within it.
        let p = unsafe { m.owners.slice::<u32>() }[i];
        if p != 0 && p != self_pid() && crate::tree::gone(p) {
            m.owners.remove::<u32>(i);
        }
    }
    m.owners.len() > 0
}

/// Frees the queues whose containers ended without removing them.
fn sweep() {
    // SAFETY: the vector is of queue addresses.
    for q in unsafe { queues().slice::<u64>() }.to_vec() {
        let m = mq(q);
        if !held(m) && (m.removida != 0 || !crate::ram::any_alive(&m.homes)) {
            delete_mq(q);
        }
    }
}

/// A container that joins an IPC namespace has the names of the queues there too.
pub fn adopt_queues() {
    let _t = lock_mq();
    // SAFETY: the vector is of queue addresses.
    for &q in unsafe { queues().slice::<u64>() }.iter() {
        let m = mq(q);
        if m.space == space() && crate::ram::any_alive(&m.homes) {
            crate::ram::join_homes(&mut m.homes);
        }
    }
}

fn name_mq(m: &Mq) -> &[u8] {
    &m.name[..m.name_len as usize]
}

fn delete_mq(a: u64) {
    let m = mq(a);
    // SAFETY: the vector is of message addresses.
    for &b in unsafe { m.msgs.slice::<u64>() }.iter() {
        // SAFETY: live message block.
        let len = unsafe { (*(b as *const Msg)).len } as usize;
        common::release_with::<Msg>(b, len);
    }
    m.msgs.release::<u64>();
    m.owners.release::<u32>();
    m.homes.release::<u32>();
    let list = queues();
    // SAFETY: the vector is of queue addresses.
    if let Some(i) = unsafe { list.slice::<u64>() }.iter().position(|&x| x == a) {
        list.remove::<u64>(i);
    }
    common::release_of::<Mq>(a);
}

/// The descriptor of a POSIX queue: the queue lives in the bus.
pub struct QueueMq {
    q: u64,
    pub read: bool,
    pub write: bool,
}

/// `mq_open`: `attr` is the guest's `struct mq_attr` (0 = default).
pub fn mq_open(name: &str, oflag: u64, attr: u64) -> Result<QueueMq, i64> {
    const O_CREAT: u64 = 0o100;
    const O_EXCL: u64 = 0o200;
    if name.is_empty() || name.contains('/') {
        return Err(-EINVAL);
    }
    if name.len() >= NAME_MQ {
        return Err(-ENAMETOOLONG);
    }
    let _t = lock_mq();
    let found = entries().iter().find(|e| {
        e.kind == MQ
            && e.ns == ns()
            && name_mq(mq(e.data)) == name.as_bytes()
            && mq(e.data).removida == 0
    });
    let q = if let Some(e) = found {
        if oflag & O_CREAT != 0 && oflag & O_EXCL != 0 {
            return Err(-EEXIST);
        }
        e.data
    } else {
        if oflag & O_CREAT == 0 {
            return Err(-ENOENT);
        }
        let (maxmsg, msgsize) = if attr == 0 {
            (10, 8192)
        } else {
            // SAFETY: the guest's struct mq_attr: flags, maxmsg, msgsize, curmsgs.
            unsafe { (mem::read(attr + 8, 8), mem::read(attr + 16, 8)) }
        };
        if maxmsg == 0 || maxmsg > 65536 || msgsize == 0 || msgsize > 1 << 24 {
            return Err(-EINVAL);
        }
        if entries().len() >= IDS_MAX {
            return Err(-ENOSPC);
        }
        sweep();
        let q = common::allocate_of::<Mq>(common::bus_base()).ok_or(-ENOMEM)?;
        let m = mq(q);
        m.space = space();
        let homes = if m.space == 0 {
            vec![crate::tree::root()]
        } else {
            // The containers that share the namespace's memory.
            common::members(0)
        };
        for root in homes {
            m.homes.push(root).ok_or(-ENOMEM)?;
        }
        queues().push(q).ok_or(-ENOMEM)?;
        m.maxmsg = maxmsg;
        m.msgsize = msgsize;
        m.name_len = name.len() as u32;
        m.name[..name.len()].copy_from_slice(name.as_bytes());
        let r = reg();
        let id = r.next;
        r.next += 1;
        let e = Ent {
            kind: MQ,
            id,
            key: 0,
            data: q,
            n: 0,
            mode: 0o600,
            dest: 0,
            creator: self_pid(),
            last: 0,
            ctime: now(),
            atime: 0,
            dtime: 0,
            ns: ns(),
            _p: 0,
        };
        if r.entries.push(e).is_none() {
            delete_mq(q);
            return Err(-ENOMEM);
        }
        q
    };
    mq(q).owners.push(self_pid()).ok_or(-ENOMEM)?;
    MQ_LOCAL.lock().expect("local mqs").push(q);
    let acc = oflag & 3;
    Ok(QueueMq {
        q,
        read: acc != 1,
        write: acc != 0,
    })
}

/// The absolute deadline (wall clock) of `mq_timed*`, as an instant.
fn deadline_abs(ts: u64) -> Result<Option<Instant>, i64> {
    if ts == 0 {
        return Ok(None);
    }
    // SAFETY: the guest's struct timespec.
    let (s, ns) = unsafe { (mem::read(ts, 8), mem::read(ts + 8, 8)) };
    if ns >= 1_000_000_000 {
        return Err(-EINVAL);
    }
    let target = Duration::new(s, ns as u32);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    Ok(Some(Instant::now() + target.saturating_sub(now)))
}

/// Cancels the notification request; the `SIGEV_THREAD` thread is released with the "removed" cookie.
fn undo_warning(m: &mut Mq) {
    if m.warn_thread == 1 {
        m.cookie[31] = NOTIFY_REMOVED;
        delivery_cookie(m);
    }
    m.warn_pid = 0;
    m.warn_signal = 0;
    m.warn_thread = 0;
    m.fired = 0;
}

const NOTIFY_WOKENUP: u8 = 1;
const NOTIFY_REMOVED: u8 = 2;

/// Delivers the `SIGEV_THREAD` cookie to the guest's netlink socket (in this process).
fn delivery_cookie(m: &mut Mq) {
    m.warn_thread = 0;
    m.warn_pid = 0;
    m.warn_signal = 0;
    if let Some(s) = crate::files::socket(u64::from(m.warn_fd)) {
        s.inject_netlink(&m.cookie);
    }
}

/// In this process: delivers the `SIGEV_THREAD` notifications that another process fired.
pub fn delivery_warnings_mq() {
    let local: Vec<u64> = MQ_LOCAL.lock().expect("queue mutex").clone();
    if local.is_empty() {
        return;
    }
    let mut signals = Vec::new();
    {
        let _t = lock_mq();
        for q in local {
            let m = mq(q);
            if m.warn_pid != self_pid() {
                continue;
            }
            if m.warn_thread == 2 {
                delivery_cookie(m);
            } else if m.fired != 0 {
                signals.push(std::mem::take(&mut m.fired));
                m.warn_pid = 0;
                m.warn_signal = 0;
            }
        }
    }
    for signal in signals {
        let info = crate::signals::Info::new(signal, SI_MESGQ, 0);
        crate::tree::send_signal(self_pid(), info);
    }
}

fn warn(m: &mut Mq) {
    if m.warn_pid == 0 {
        return;
    }
    let (pid, signal) = (m.warn_pid, m.warn_signal);
    if m.warn_thread == 1 {
        m.cookie[31] = NOTIFY_WOKENUP;
        if pid == self_pid() {
            delivery_cookie(m);
        } else {
            m.warn_thread = 2;
            crate::tree::warn_mq(m.warn_root, pid);
        }
        return;
    }
    if signal != 0 && !crate::tree::exist(pid) {
        m.fired = signal;
        crate::tree::warn_mq(m.warn_root, pid);
        return;
    }
    m.warn_pid = 0;
    m.warn_signal = 0;
    if signal != 0 {
        crate::tree::kill(crate::tree::virt(pid) as i32, signal);
    }
}

impl QueueMq {
    /// (can read, can write) for poll.
    pub fn ready(&self) -> (bool, bool) {
        let _t = lock_mq();
        let m = mq(self.q);
        (m.msgs.len() > 0, (m.msgs.len() as u64) < m.maxmsg)
    }

    pub fn send(&self, msg: u64, len: u64, prio: u64, ts: u64, without_wait: bool) -> i64 {
        if !self.write {
            return -EBADF;
        }
        if prio >= 32768 {
            return -EINVAL;
        }
        let deadline = match deadline_abs(ts) {
            Ok(p) => p,
            Err(e) => return e,
        };
        {
            let _t = lock_mq();
            if len > mq(self.q).msgsize {
                return -EMSGSIZE;
            }
        }
        // SAFETY: `len` bytes of the guest's message.
        let text = unsafe { mem::slice(msg, len as usize) };
        let mut first = true;
        fifo::wait(without_wait, Some(MQ_BELL | self.q), || {
            let m = mq(self.q);
            if (m.msgs.len() as u64) >= m.maxmsg {
                if !first && deadline.is_some_and(|p| Instant::now() >= p) {
                    return Some(-ETIMEDOUT);
                }
                first = false;
                return None;
            }
            let Some(b) = common::allocate_with::<Msg>(common::bus_base(), len as usize) else {
                return Some(-ENOMEM);
            };
            // SAFETY: freshly allocated block with room for the header and the text.
            unsafe {
                (*(b as *mut Msg)).kind = prio as i64;
                (*(b as *mut Msg)).len = len;
                mem::slice_mut(b + size_of::<Msg>() as u64, len as usize).copy_from_slice(text);
            }
            // SAFETY: the vector is of message addresses.
            let list = unsafe { m.msgs.slice::<u64>() };
            // SAFETY: live message blocks.
            let pos = list
                .iter()
                .position(|&x| unsafe { (*(x as *const Msg)).kind } < prio as i64)
                .unwrap_or(list.len());
            let was_empty = list.is_empty();
            if m.msgs.insert(pos, b).is_none() {
                common::release_with::<Msg>(b, len as usize);
                return Some(-ENOMEM);
            }
            if was_empty && m.waiting == 0 {
                warn(m);
            }
            Some(0)
        })
    }

    pub fn receive(&self, buf: u64, size: u64, prio: u64, ts: u64, without_wait: bool) -> i64 {
        if !self.read {
            return -EBADF;
        }
        let deadline = match deadline_abs(ts) {
            Ok(p) => p,
            Err(e) => return e,
        };
        {
            let _t = lock_mq();
            if size < mq(self.q).msgsize {
                return -EMSGSIZE;
            }
            mq(self.q).waiting += 1;
        }
        let mut first = true;
        let r = fifo::wait(without_wait, Some(MQ_BELL | self.q), || {
            let m = mq(self.q);
            if m.msgs.len() == 0 {
                if !first && deadline.is_some_and(|p| Instant::now() >= p) {
                    return Some(-ETIMEDOUT);
                }
                first = false;
                return None;
            }
            // SAFETY: the vector is of message addresses.
            let b = unsafe { m.msgs.slice::<u64>() }[0];
            m.msgs.remove::<u64>(0);
            // SAFETY: live message block; the guest provided `size >= msgsize` bytes.
            unsafe {
                let (p, len) = ((*(b as *const Msg)).kind, (*(b as *const Msg)).len);
                mem::slice_mut(buf, len as usize)
                    .copy_from_slice(mem::slice(b + size_of::<Msg>() as u64, len as usize));
                if prio != 0 {
                    mem::write(prio, 4, p as u64);
                }
                common::release_with::<Msg>(b, len as usize);
                Some(len as i64)
            }
        });
        let _t = lock_mq();
        let m = mq(self.q);
        m.waiting = m.waiting.saturating_sub(1);
        r
    }

    /// `mq_notify`: `sev` is the guest's `struct sigevent` (0 cancels the request).
    pub fn notify(&self, sev: u64) -> i64 {
        let _t = lock_mq();
        let m = mq(self.q);
        if sev == 0 {
            if m.warn_pid == self_pid() {
                undo_warning(m);
            }
            return 0;
        }
        // SAFETY: the guest's struct sigevent: signo at 8 and notify at 12.
        let (signo, como) =
            unsafe { (mem::read(sev + 8, 4) as u32, mem::read(sev + 12, 4) as u32) };
        let signal = match como {
            // SIGEV_SIGNAL and SIGEV_NONE.
            0 if signo == 0 || signo > 64 => return -EINVAL,
            0 => signo,
            1 => 0,
            // SIGEV_THREAD: the signo is the descriptor of a netlink socket and the value points to the
            // 32-byte cookie that the notification returns.
            2 => 0,
            _ => return -ENOSYS,
        };
        if m.warn_pid != 0 && !crate::tree::gone(m.warn_pid) {
            return -EBUSY;
        }
        m.warn_thread = 0;
        if como == 2 {
            // SAFETY: sigev_value.sival_ptr at the start of the struct, pointing to 32 bytes.
            let ptr = unsafe { mem::read(sev, 8) };
            if crate::files::socket(u64::from(signo)).is_none() {
                return -EBADF;
            }
            if ptr == 0 {
                return -EFAULT;
            }
            // SAFETY: the guest's 32-byte cookie.
            m.cookie.copy_from_slice(unsafe { mem::slice(ptr, 32) });
            m.warn_thread = 1;
            m.warn_fd = signo;
        }
        m.warn_pid = self_pid();
        m.warn_root = crate::tree::root();
        m.warn_signal = signal;
        0
    }

    /// `mq_getsetattr`: returns the attributes in `stale`; only `mq_flags` changes.
    pub fn attributes(
        &self,
        new: u64,
        stale: u64,
        without_wait: &std::sync::atomic::AtomicBool,
    ) -> i64 {
        use std::sync::atomic::Ordering::Relaxed;
        let _t = lock_mq();
        let m = mq(self.q);
        if stale != 0 {
            // SAFETY: the guest's 64-byte struct mq_attr.
            let p = unsafe { mem::slice_mut(stale, 64) };
            p.fill(0);
            write_u64(
                p,
                0,
                if without_wait.load(Relaxed) {
                    0o4000
                } else {
                    0
                },
            );
            write_u64(p, 8, m.maxmsg);
            write_u64(p, 16, m.msgsize);
            write_u64(p, 24, m.msgs.len() as u64);
        }
        if new != 0 {
            // SAFETY: the guest's struct mq_attr.
            let flags = unsafe { mem::read(new, 8) };
            without_wait.store(flags & 0o4000 != 0, Relaxed);
        }
        0
    }

    /// For `SCM_RIGHTS`: the descriptor in flight holds the queue.
    pub fn in_flight(&self) -> u64 {
        let _t = lock_mq();
        common::sure(|| mq(self.q).owners.push_of(0u32, |&p| p));
        self.q
    }

    /// The descriptor that arrived: takes over the reference that was in flight.
    pub fn arrived(q: u64, read: bool, write: bool) -> QueueMq {
        let _t = lock_mq();
        let m = mq(q);
        common::sure(|| m.owners.push_of(self_pid(), |&p| p));
        disown(m, 0);
        MQ_LOCAL.lock().expect("local mqs").push(q);
        QueueMq { q, read, write }
    }
}

impl Drop for QueueMq {
    fn drop(&mut self) {
        let _t = lock_mq();
        {
            let mut l = MQ_LOCAL.lock().expect("local mqs");
            if let Some(i) = l.iter().position(|&q| q == self.q) {
                l.remove(i);
            }
        }
        let m = mq(self.q);
        if m.warn_pid == self_pid() {
            undo_warning(m);
            m.warn_pid = 0;
        }
        disown(m, self_pid());
        if !held(m) && m.removida != 0 {
            delete_mq(self.q);
        }
    }
}

/// `mq_unlink`: removes the name; the queue goes away when the last descriptor closes.
pub fn mq_unlink(name: &str) -> i64 {
    let _t = lock_mq();
    let Some(i) = entries().iter().position(|e| {
        e.kind == MQ
            && e.ns == ns()
            && name_mq(mq(e.data)) == name.as_bytes()
            && mq(e.data).removida == 0
    }) else {
        return -ENOENT;
    };
    let q = entries()[i].data;
    reg().entries.remove::<Ent>(i);
    let m = mq(q);
    m.removida = 1;
    if !held(m) {
        delete_mq(q);
    }
    0
}

/// In the parent, right after the fork: the child inherits the open queue descriptors.
pub fn to_child(child: u32) {
    let local = MQ_LOCAL.lock().expect("local mqs").clone();
    if local.is_empty() {
        return;
    }
    let _t = lock_mq();
    for q in local {
        common::sure(|| mq(q).owners.push_of(child, |&p| p));
    }
}

// ---- system names and namespaces ----

const CLONE_FS: u64 = 0x200;
const CLONE_FILES: u64 = 0x400;
const CLONE_NEWNS: u64 = 0x2_0000;
const CLONE_SYSVSEM: u64 = 0x4_0000;
const CLONE_NEWCGROUP: u64 = 0x0200_0000;
const CLONE_NEWUTS: u64 = 0x0400_0000;
const CLONE_NEWIPC: u64 = 0x0800_0000;
const CLONE_NEWUSER: u64 = 0x1000_0000;
const CLONE_NEWPID: u64 = 0x2000_0000;
const CLONE_NEWNET: u64 = 0x4000_0000;

/// The container's hostname and domain name. With the lock held.
fn uts_names() -> &'static mut [Name; 2] {
    let p = common::uts_root();
    // SAFETY: field of the container's block; zero means "not created yet".
    unsafe {
        if *p == 0 {
            *p = common::sure(|| common::allocate_of::<[Name; 2]>(0));
        }
        &mut *(*p as *mut [Name; 2])
    }
}

fn name_of(n: &Name, default: &str) -> String {
    if n.defined == 0 {
        return default.into();
    }
    String::from_utf8_lossy(&n.b[..n.len as usize]).into_owned()
}

/// The hostname (`domain == false`) or the domain name, as `uname` shows them.
pub fn uts(domain: bool) -> String {
    let i = usize::from(domain);
    let default = if domain { "(none)" } else { "elfo" };
    if let Some(l) = UTS_LOCAL.lock().expect("uts").as_ref() {
        return name_of(&l[i], default);
    }
    let _t = common::lock();
    name_of(&uts_names()[i], default)
}

/// Sets the hostname or domain name from the manifest, before the guest starts.
pub fn init_uts(domain: bool, text: &str) {
    if text.is_empty() || text.len() > 64 {
        return;
    }
    let mut n = Name {
        defined: 1,
        len: text.len() as u32,
        b: [0; 65],
    };
    n.b[..text.len()].copy_from_slice(text.as_bytes());
    let i = usize::from(domain);
    if let Some(l) = UTS_LOCAL.lock().expect("uts").as_mut() {
        l[i] = n;
        return;
    }
    let _t = common::lock();
    uts_names()[i] = n;
}

/// `sethostname` and `setdomainname`.
pub fn define_uts(domain: bool, name: u64, len: u64) -> i64 {
    if len > 64 {
        return -EINVAL;
    }
    if name == 0 {
        return -EFAULT;
    }
    let mut n = Name {
        defined: 1,
        len: len as u32,
        b: [0; 65],
    };
    // SAFETY: `len` bytes of the guest.
    n.b[..len as usize].copy_from_slice(unsafe { mem::slice(name, len as usize) });
    let i = usize::from(domain);
    if let Some(l) = UTS_LOCAL.lock().expect("uts").as_mut() {
        l[i] = n;
        return 0;
    }
    let _t = common::lock();
    uts_names()[i] = n;
    0
}

/// `unshare`: what Windows does not separate, the loader separates on its own.
pub fn unshare(flags: u64) -> i64 {
    let known = CLONE_FS
        | CLONE_FILES
        | CLONE_NEWNS
        | CLONE_SYSVSEM
        | CLONE_NEWCGROUP
        | CLONE_NEWUTS
        | CLONE_NEWIPC
        | CLONE_NEWUSER
        | CLONE_NEWPID
        | CLONE_NEWNET;
    if flags & !known != 0 {
        return -EINVAL;
    }
    // No way to give the process its own pid numbering or network stack.
    if flags & (CLONE_NEWPID | CLONE_NEWNET) != 0 {
        return -EPERM;
    }
    if flags & CLONE_NEWUTS != 0 {
        let current = [uts_name(false), uts_name(true)];
        *UTS_LOCAL.lock().expect("uts") = Some(current);
        let _t = common::lock();
        let r = reg();
        r.next_ns += 1;
        UTS_NS.store(r.next_ns, std::sync::atomic::Ordering::Relaxed);
    }
    if flags & CLONE_NEWIPC != 0 {
        let _t = common::lock();
        let r = reg();
        r.next_ns += 1;
        IPC_NS.store(r.next_ns, std::sync::atomic::Ordering::Relaxed);
        UNDO.lock().expect("undo").clear();
    }
    0
}

fn uts_name(domain: bool) -> Name {
    let s = uts(domain);
    let mut n = Name {
        defined: 1,
        len: s.len() as u32,
        b: [0; 65],
    };
    n.b[..s.len()].copy_from_slice(s.as_bytes());
    n
}
