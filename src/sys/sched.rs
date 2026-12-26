//! Scheduling: the policy, the real-time priority and the `nice` of each thread, as
//! kernel/sched/core.c keeps them, and the priority they give the thread in Windows.
//!
//! They belong to the process of the thread. Another process of the container asks it for them
//! (`procpeer`), and has it check and make the changes.

use super::errno::{E2BIG, EACCES, EBUSY, EFAULT, EINVAL, EOPNOTSUPP, EPERM, ESRCH};
use super::info;
use crate::{caps, cred, limits, mem, procpeer, threads, tree};
use std::sync::atomic::{AtomicI32, Ordering::Relaxed};
use windows_sys::Win32::Foundation::{FILETIME, HANDLE};
use windows_sys::Win32::System::Threading::{
    ABOVE_NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcess, GetCurrentThread,
    GetThreadTimes, HIGH_PRIORITY_CLASS, IDLE_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS,
    SetPriorityClass, SetThreadAffinityMask, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL,
};

const PAGE: u64 = 4096;
const PRIO_PROCESS: u64 = 0;
const PRIO_PGRP: u64 = 1;
const PRIO_USER: u64 = 2;
/// The round of SCHED_RR (`RR_TIMESLICE`), in nanoseconds.
const RR_SLICE: u64 = 100_000_000;
const CAP_SYS_NICE: usize = 23;
const RLIMIT_NICE: u64 = 13;
const RLIMIT_RTPRIO: u64 = 14;

const NORMAL: u32 = 0;
const FIFO: u32 = 1;
const RR: u32 = 2;
const BATCH: u32 = 3;
const IDLE: u32 = 5;
const DEADLINE: u32 = 6;
/// `sched_setparam`, and `sched_setattr` with SCHED_FLAG_KEEP_POLICY.
const SAME: u32 = u32::MAX;
/// SCHED_RESET_ON_FORK, as it goes along with the policy.
const RESET_ON_FORK: u32 = 0x4000_0000;

const FLAG_RESET_ON_FORK: u64 = 0x01;
const FLAG_KEEP_POLICY: u64 = 0x08;
const FLAG_KEEP_PARAMS: u64 = 0x10;
/// SCHED_FLAG_RECLAIM and SCHED_FLAG_DL_OVERRUN, which go with a deadline.
const FLAG_DEADLINE: u64 = 0x06;
/// Shortest and longest period (`kernel.sched_deadline_period_min_us` and `_max_us`), in ns.
const PERIOD: std::ops::RangeInclusive<u64> = 100_000..=(1 << 22) * 1000;
/// What of each processor the real-time tasks may have, 95 %, in parts of 2^20.
const BANDWIDTH: u64 = (950_000 << 20) / 1_000_000;
const FLAG_UTIL_CLAMP: u64 = 0x60;
const FLAG_ALL: u64 = 0x7f;

/// Sizes of `struct sched_attr`: the first version, and with the utilization clamps.
const ATTR_SIZE_VER0: u64 = 48;
const ATTR_SIZE: u64 = 56;

fn is_fair(policy: u32) -> bool {
    matches!(policy, NORMAL | BATCH)
}

fn is_real_time(policy: u32) -> bool {
    matches!(policy, FIFO | RR)
}

/// How a thread is scheduled.
#[derive(Clone, Copy, Default)]
pub struct Sched {
    pub policy: u32,
    /// 1 to 99 under SCHED_FIFO and SCHED_RR, else 0.
    pub real_time: u32,
    pub nice: i32,
    reset_on_fork: bool,
}

impl Sched {
    /// As in `/proc/<pid>/stat`: 20 plus `nice`, and below 0 the real-time ones.
    pub fn priority(self) -> i32 {
        if self.policy == DEADLINE {
            -101
        } else if is_real_time(self.policy) {
            -1 - self.real_time as i32
        } else {
            20 + self.nice
        }
    }

    fn pack(self) -> u32 {
        self.policy | self.real_time << 8 | u32::from(self.reset_on_fork) << 16
    }

    fn unpack(v: u32, nice: i32) -> Sched {
        Sched {
            policy: v & 0xff,
            real_time: v >> 8 & 0xff,
            nice,
            reset_on_fork: v >> 16 & 1 != 0,
        }
    }

    /// Of a new thread or process of this one (`sched_fork`).
    fn child(mut self) -> Sched {
        if self.reset_on_fork {
            if self.urgent() {
                return Sched::default();
            }
            self.nice = self.nice.max(0);
            self.reset_on_fork = false;
        }
        self
    }

    /// Runs before the fair tasks.
    fn urgent(self) -> bool {
        is_real_time(self.policy) || self.policy == DEADLINE
    }
}

/// Of the thread of entry `i` of this process.
pub fn of(i: usize) -> Sched {
    Sched::unpack(threads::sched(i), threads::nice(i))
}

/// The `nice` that the priority class of the process stands for: the one it was given while it
/// had a single thread. What the loader's own threads run at.
static NICE: AtomicI32 = AtomicI32::new(0);

pub fn first_nice() -> i32 {
    NICE.load(Relaxed)
}

fn level(nice: i32) -> i32 {
    match nice {
        ..=-11 => 2,
        -10..=-1 => 1,
        0 => 0,
        1..=14 => -1,
        _ => -2,
    }
}

fn set_class(nice: i32) {
    NICE.store(nice, Relaxed);
    let class = match level(nice) {
        2 => HIGH_PRIORITY_CLASS,
        1 => ABOVE_NORMAL_PRIORITY_CLASS,
        0 => NORMAL_PRIORITY_CLASS,
        -1 => BELOW_NORMAL_PRIORITY_CLASS,
        _ => IDLE_PRIORITY_CLASS,
    };
    // SAFETY: pseudo-handle of the current process.
    unsafe { SetPriorityClass(GetCurrentProcess(), class) };
}

/// Gives the thread its priority in Windows. The real-time ones, which run before any other on
/// Linux, take the highest that needs no privilege: 15, above every thread of the normal classes
/// and below the real-time ones of Windows, so that the machine goes on answering.
fn apply(i: usize) {
    let s = of(i);
    // Windows has no deadlines: such a thread runs as the real-time ones.
    let level = if s.urgent() {
        THREAD_PRIORITY_TIME_CRITICAL
    } else if s.nice == first_nice() {
        0
    } else {
        level(s.nice)
    };
    // SAFETY: handle of a live thread; a closed one only makes the call fail.
    unsafe { SetThreadPriority(threads::handle_at(i), level) };
}

/// Runs `f`, a sleep of the thread of entry `i`, one level above its own. On Linux whoever wakes
/// runs at once; Windows only favors who an event wakes, and has who a timer wakes wait for the
/// turn of the others to end.
pub fn wake_first(i: usize, f: impl FnOnce()) {
    let s = of(i);
    if s.urgent() {
        return f();
    }
    let own = if s.nice == first_nice() {
        0
    } else {
        level(s.nice)
    };
    // SAFETY: pseudo-handle of the current thread.
    unsafe { SetThreadPriority(GetCurrentThread(), (own + 1).min(2)) };
    f();
    // As it is now: another thread may have changed it meanwhile.
    apply(i);
}

fn put(i: usize, s: Sched) {
    threads::set_nice(i, s.nice);
    threads::set_sched(i, s.pack());
}

/// The new thread of entry `i`, made by one scheduled as `maker`.
pub fn inherit(i: usize, maker: Sched) {
    put(i, maker.child());
    let s = of(i);
    if s.urgent() || s.nice != first_nice() {
        apply(i);
    }
}

/// In the child of a fork, whose thread is entry `i`. `maker` is None when the loader forked, for
/// a process that enters the container (`exec`): it has the priorities of a new container.
pub fn in_child(i: usize, maker: Option<Sched>) {
    let s = maker.map_or_else(Sched::default, Sched::child);
    // Windows passes on only the low classes.
    if s.nice != 0 || first_nice() != 0 {
        set_class(s.nice);
    }
    if maker.is_some() {
        put(i, s);
        if s.urgent() {
            apply(i);
        }
    }
}

/// The time the thread ran, in 100 ns.
pub fn ran(thread: HANDLE) -> u64 {
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut t = [zero; 4];
    let [made, ended, kernel, user] = &mut t;
    // SAFETY: handle of a live thread; a closed one only makes the call fail.
    unsafe { GetThreadTimes(thread, made, ended, kernel, user) };
    let of = |t: FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
    of(t[2]) + of(t[3])
}

/// Who asks for a change.
#[derive(Clone, Copy)]
struct Caller {
    euid: u32,
    /// Has CAP_SYS_NICE.
    capable: bool,
}

impl Caller {
    fn this() -> Caller {
        Caller {
            euid: cred::ids()[1],
            capable: caps::has(CAP_SYS_NICE),
        }
    }

    /// `check_same_owner`, where the owner is this process.
    fn owns(self) -> bool {
        let [uid, euid, ..] = cred::ids();
        self.euid == euid || self.euid == uid
    }
}

/// `is_nice_reduction`: whether RLIMIT_NICE of this process lets it have `nice`.
fn within_limit(nice: i32) -> bool {
    (20 - nice) as u64 <= limits::rlimit(RLIMIT_NICE).0
}

struct Change {
    policy: u32,
    flags: u64,
    real_time: u32,
    nice: i32,
    /// `sched_setscheduler`, which does not touch `nice`.
    keep_nice: bool,
    /// Under SCHED_DEADLINE, in ns.
    runtime: u64,
    deadline: u64,
    period: u64,
}

impl Change {
    /// `__checkparam_dl`.
    fn deadline_fits(&self) -> bool {
        let period = if self.period != 0 {
            self.period
        } else {
            self.deadline
        };
        (1024..=self.deadline).contains(&self.runtime)
            && self.deadline <= period
            && PERIOD.contains(&period)
    }

    fn bandwidth(&self) -> u64 {
        let period = if self.period != 0 {
            self.period
        } else {
            self.deadline
        };
        (self.runtime << 20) / period
    }
}

/// The bandwidth of the SCHED_DEADLINE threads of this process, without that of entry `but`.
fn own_bandwidth(but: usize) -> u64 {
    threads::tids()
        .into_iter()
        .filter_map(|t| threads::entry(u64::from(t)))
        .filter(|&i| i != but && of(i).policy == DEADLINE)
        .map(|i| {
            let [runtime, _, period, _] = threads::deadline(i);
            (runtime << 20) / period.max(1)
        })
        .sum()
}

/// Tells the others what the threads of this process hold.
pub fn publish_bandwidth() {
    tree::set_deadline_bandwidth(own_bandwidth(usize::MAX));
}

/// The thread of entry `i` ends.
pub fn ending(i: usize) {
    if of(i).policy == DEADLINE {
        tree::set_deadline_bandwidth(own_bandwidth(i));
    }
}

/// A SCHED_DEADLINE thread makes no other unless the new one starts as a normal one
/// (`sched_fork`).
pub fn may_not_fork() -> bool {
    threads::entry(0).is_some_and(|i| {
        let s = of(i);
        s.policy == DEADLINE && !s.reset_on_fork
    })
}

/// Whether the thread may run on every processor of the container.
fn may_run_everywhere(mask: u64) -> bool {
    let all = crate::cpusets::visible();
    mask & all == all
}

/// `__sched_setscheduler` for the thread of entry `i` of this process.
fn change(i: usize, by: Caller, mut c: Change) -> i64 {
    let now = of(i);
    let [runtime, deadline, period, flags] = threads::deadline(i);
    if c.flags & FLAG_KEEP_PARAMS != 0 {
        (c.nice, c.real_time) = (now.nice, now.real_time);
        if now.policy == DEADLINE {
            (c.runtime, c.deadline, c.period) = (runtime, deadline, period);
            c.flags = c.flags & !FLAG_DEADLINE | flags;
        }
    }
    if c.keep_nice {
        c.nice = now.nice;
    }
    let mut reset = c.flags & FLAG_RESET_ON_FORK != 0;
    if c.policy == SAME {
        (c.policy, reset) = (now.policy, now.reset_on_fork);
    }
    let real_time = is_real_time(c.policy);
    if !(real_time || is_fair(c.policy) || matches!(c.policy, IDLE | DEADLINE))
        || c.flags & !FLAG_ALL != 0
        || c.real_time > 99
        || real_time != (c.real_time != 0)
        || c.policy == DEADLINE && !c.deadline_fits()
    {
        return -EINVAL;
    }
    let most = limits::rlimit(RLIMIT_RTPRIO).0;
    let privileged = is_fair(c.policy) && c.nice < now.nice && !within_limit(c.nice)
        || real_time && c.policy != now.policy && most == 0
        || c.real_time > now.real_time && u64::from(c.real_time) > most
        || c.policy == DEADLINE
        || now.policy == IDLE && c.policy != IDLE && !within_limit(now.nice)
        || !by.owns()
        || now.reset_on_fork && !reset;
    if privileged && !by.capable {
        return -EPERM;
    }
    // As a kernel without CONFIG_UCLAMP_TASK.
    if c.flags & FLAG_UTIL_CLAMP != 0 {
        return -EOPNOTSUPP;
    }
    // As `dl_b->lock`: no other thread of the container is admitted between the sum of what is
    // held and the publication of what this one takes.
    let _admission = (c.policy == DEADLINE).then(crate::ram::common::lock);
    if c.policy == DEADLINE {
        // As under a cpuset narrower than the machine, or with an affinity that leaves some out.
        let narrowed = crate::limits::all().contains_key("cpuset")
            && !may_run_everywhere(crate::cpusets::machine() & !crate::cpusets::reserved_mask());
        if narrowed || !may_run_everywhere(info::thread_mask(threads::handle_at(i))) {
            return -EPERM;
        }
        let others = own_bandwidth(i) + tree::deadline_bandwidth_of_others();
        let room = BANDWIDTH * u64::from(crate::cpusets::visible().count_ones());
        if others + c.bandwidth() > room {
            return -EBUSY;
        }
        let period = if c.period != 0 { c.period } else { c.deadline };
        threads::set_deadline(i, [c.runtime, c.deadline, period, c.flags & FLAG_DEADLINE]);
    }
    let new = Sched {
        policy: c.policy,
        real_time: c.real_time,
        nice: now.nice,
        reset_on_fork: reset,
    };
    threads::set_sched(i, new.pack());
    if c.policy == DEADLINE || now.policy == DEADLINE {
        publish_bandwidth();
    }
    if is_fair(c.policy) && c.nice != now.nice {
        renice(i, c.nice);
    } else if new.urgent() != now.urgent() {
        apply(i);
    }
    0
}

/// `nice` belongs to a thread, as on Linux; the only thread of a process sets it for all of it.
fn renice(i: usize, nice: i32) {
    threads::set_nice(i, nice);
    if threads::tids().len() == 1 {
        set_class(nice);
    }
    apply(i);
}

/// `set_one_prio` for the thread of entry `i` of this process.
fn set_priority(i: usize, by: Caller, nice: i32) -> i64 {
    if !(by.owns() || by.capable) {
        return -EPERM;
    }
    if nice < threads::nice(i) && !(within_limit(nice) || by.capable) {
        return -EACCES;
    }
    renice(i, nice);
    0
}

/// `__sched_setaffinity` for a thread of this process.
fn set_mask(i: usize, by: Caller, wanted: u64) -> i64 {
    if !(by.owns() || by.capable) {
        return -EPERM;
    }
    let wanted = wanted & crate::cpusets::visible();
    if wanted != 0 && of(i).policy == DEADLINE && !may_run_everywhere(wanted) {
        return -EBUSY;
    }
    // SAFETY: a live thread of this process.
    if wanted == 0 || unsafe { SetThreadAffinityMask(threads::handle_at(i), wanted as usize) } == 0
    {
        return -EINVAL;
    }
    0
}

/// What another process of the container wants of a thread of this one: its number, `get`, `set`,
/// `nice`, `mask` or `pin`, and the values.
pub fn answer(words: &[&str]) -> i64 {
    let [tid, what, values @ ..] = words else {
        return -EINVAL;
    };
    let Some(i) = tid.parse().ok().and_then(threads::entry) else {
        return -ESRCH;
    };
    let v: Vec<i64> = values.iter().filter_map(|v| v.parse().ok()).collect();
    match (*what, v.as_slice()) {
        ("get", []) => i64::from(of(i).pack()) << 8 | i64::from(threads::nice(i) + 20),
        ("deadline", &[which @ 0..4]) => threads::deadline(i)[which as usize] as i64,
        // Half of the mask at a time: a whole one can look like an error.
        ("mask", &[half]) => {
            (info::thread_mask(threads::handle_at(i)) >> (32 * half) & 0xffff_ffff) as i64
        }
        (what, &[euid, capable, ref values @ ..]) => {
            let by = Caller {
                euid: euid as u32,
                capable: capable != 0,
            };
            match (what, values) {
                ("nice", &[nice]) => set_priority(i, by, nice as i32),
                ("pin", &[low, high]) => set_mask(i, by, low as u64 | (high as u64) << 32),
                (
                    "set",
                    &[
                        policy,
                        flags,
                        real_time,
                        nice,
                        keep_nice,
                        runtime,
                        deadline,
                        period,
                    ],
                ) => change(
                    i,
                    by,
                    Change {
                        policy: policy as u32,
                        flags: flags as u64,
                        real_time: real_time as u32,
                        nice: nice as i32,
                        keep_nice: keep_nice != 0,
                        runtime: runtime as u64,
                        deadline: deadline as u64,
                        period: period as u64,
                    },
                ),
                _ => -EINVAL,
            }
        }
        _ => -EINVAL,
    }
}

/// Asks the process that has the thread `tid`.
fn elsewhere(tid: u64, what: &str, values: &[i64]) -> i64 {
    let owner = u32::try_from(tid).ok().and_then(tree::owner);
    let Some(owner) = owner.filter(|&p| p != std::process::id()) else {
        return -ESRCH;
    };
    let mut words = vec![tid.to_string(), what.to_string()];
    words.extend(values.iter().map(i64::to_string));
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    procpeer::ask_sched(owner, &words).unwrap_or(-ESRCH)
}

fn get(tid: u64) -> Result<Sched, i64> {
    if let Some(i) = threads::entry(tid) {
        return Ok(of(i));
    }
    match elsewhere(tid, "get", &[]) {
        e if e < 0 => Err(e),
        v => Ok(Sched::unpack((v >> 8) as u32, (v & 0xff) as i32 - 20)),
    }
}

fn set(tid: u64, c: Change) -> i64 {
    let by = Caller::this();
    if let Some(i) = threads::entry(tid) {
        return change(i, by, c);
    }
    let values = [
        i64::from(by.euid),
        i64::from(by.capable),
        i64::from(c.policy),
        c.flags as i64,
        i64::from(c.real_time),
        i64::from(c.nice),
        i64::from(c.keep_nice),
        c.runtime as i64,
        c.deadline as i64,
        c.period as i64,
    ];
    elsewhere(tid, "set", &values)
}

/// `sched_setscheduler` (and `sched_setparam`, with no policy).
pub fn sched_setscheduler(pid: u64, policy: Option<u64>, param: u64) -> i64 {
    let policy = policy.map_or(SAME, |p| p as u32);
    if param == 0 || (pid as i32) < 0 || policy != SAME && (policy as i32) < 0 {
        return -EINVAL;
    }
    // SAFETY: the guest's `struct sched_param`, one int.
    let real_time = unsafe { mem::read(param, 4) } as u32;
    let reset = policy != SAME && policy & RESET_ON_FORK != 0;
    let c = Change {
        policy: if reset {
            policy & !RESET_ON_FORK
        } else {
            policy
        },
        flags: if reset { FLAG_RESET_ON_FORK } else { 0 },
        real_time,
        nice: 0,
        keep_nice: true,
        runtime: 0,
        deadline: 0,
        period: 0,
    };
    set(pid, c)
}

pub fn sched_setattr(pid: u64, attr: u64, flags: u64) -> i64 {
    if attr == 0 || (pid as i32) < 0 || flags != 0 {
        return -EINVAL;
    }
    // SAFETY: the guest's structure, whose first field is its size.
    let mut size = unsafe { mem::read(attr, 4) };
    if size == 0 {
        size = ATTR_SIZE_VER0;
    }
    let too_big = || {
        // SAFETY: the guest's size field, which the kernel rewrites with the size it knows.
        unsafe { mem::write(attr, 4, ATTR_SIZE) };
        -E2BIG
    };
    if !(ATTR_SIZE_VER0..=PAGE).contains(&size) {
        return too_big();
    }
    // SAFETY: the guest passed `size` bytes.
    let bytes = unsafe { mem::slice(attr, size as usize) };
    // What a newer program knows and this one does not has to be zero.
    if bytes.iter().skip(ATTR_SIZE as usize).any(|&b| b != 0) {
        return too_big();
    }
    let field = |at: usize, len: usize| {
        let mut v = [0u8; 8];
        if at + len <= bytes.len() {
            v[..len].copy_from_slice(&bytes[at..at + len]);
        }
        u64::from_le_bytes(v)
    };
    let mut policy = field(4, 4) as u32;
    let flags = field(8, 8);
    if flags & FLAG_UTIL_CLAMP != 0 && size < ATTR_SIZE || (policy as i32) < 0 {
        return -EINVAL;
    }
    if flags & FLAG_KEEP_POLICY != 0 {
        policy = SAME;
    }
    let c = Change {
        policy,
        flags,
        real_time: field(20, 4) as u32,
        nice: (field(16, 4) as i32).clamp(-20, 19),
        keep_nice: false,
        runtime: field(24, 8),
        deadline: field(32, 8),
        period: field(40, 8),
    };
    set(pid, c)
}

/// `sched_getattr`: in as much of the structure as fits.
pub fn sched_getattr(pid: u64, attr: u64, size: u64, flags: u64) -> i64 {
    if attr == 0 || (pid as i32) < 0 || !(ATTR_SIZE_VER0..=PAGE).contains(&size) || flags != 0 {
        return -EINVAL;
    }
    let s = match get(pid) {
        Ok(s) => s,
        Err(e) => return e,
    };
    let size = size.min(ATTR_SIZE);
    let mut out = [0u8; ATTR_SIZE as usize];
    out[0..4].copy_from_slice(&(size as u32).to_le_bytes());
    out[4..8].copy_from_slice(&s.policy.to_le_bytes());
    let mut flags = u64::from(s.reset_on_fork);
    // `get_params`: one of the three.
    if s.policy == DEADLINE {
        let values = match threads::entry(pid) {
            Some(i) => threads::deadline(i),
            None => std::array::from_fn(|n| elsewhere(pid, "deadline", &[n as i64]).max(0) as u64),
        };
        for (at, v) in [24, 32, 40].into_iter().zip(values) {
            out[at..at + 8].copy_from_slice(&v.to_le_bytes());
        }
        flags |= values[3];
    } else if is_real_time(s.policy) {
        out[20..24].copy_from_slice(&s.real_time.to_le_bytes());
    } else {
        out[16..20].copy_from_slice(&s.nice.to_le_bytes());
    }
    out[8..16].copy_from_slice(&flags.to_le_bytes());
    // SAFETY: the guest passed at least `size` bytes.
    unsafe { mem::slice_mut(attr, size as usize) }.copy_from_slice(&out[..size as usize]);
    0
}

pub fn sched_getscheduler(pid: u64) -> i64 {
    if (pid as i32) < 0 {
        return -EINVAL;
    }
    get(pid).map_or_else(
        |e| e,
        |s| i64::from(s.policy | if s.reset_on_fork { RESET_ON_FORK } else { 0 }),
    )
}

pub fn sched_getparam(pid: u64, param: u64) -> i64 {
    if param == 0 || (pid as i32) < 0 {
        return -EINVAL;
    }
    match get(pid) {
        Ok(s) => {
            // SAFETY: the guest's `struct sched_param`, one int.
            unsafe { mem::write(param, 4, u64::from(s.real_time)) };
            0
        }
        Err(e) => e,
    }
}

/// `sched_get_priority_max` and `_min`.
pub fn sched_priority_limit(policy: u64, max: bool) -> i64 {
    match policy as u32 {
        FIFO | RR => {
            if max {
                99
            } else {
                1
            }
        }
        NORMAL | BATCH | IDLE | DEADLINE => 0,
        _ => -EINVAL,
    }
}

/// The threads `which` and `who` name, for `PRIO_PGRP` and `PRIO_USER`.
fn named(which: u64, who: u32) -> Vec<u64> {
    let wanted = match (which, who) {
        (PRIO_PGRP, 0) => tree::group(std::process::id()).unwrap_or(0),
        (PRIO_USER, 0) => cred::ids()[0],
        _ => who,
    };
    let mut all = Vec::new();
    for p in tree::visible() {
        let of_it = if which == PRIO_PGRP {
            tree::group(p)
        } else {
            tree::uid_of(p)
        };
        if of_it != Some(wanted) {
            continue;
        }
        if p == std::process::id() {
            all.extend(threads::tids().into_iter().map(u64::from));
        } else {
            all.push(u64::from(tree::virt(p)));
            all.extend(tree::threads_of(p).into_iter().map(u64::from));
        }
    }
    all
}

/// `set_one_prio` for thread `tid`, of this process or of another.
fn set_one(tid: u64, by: Caller, nice: i32) -> i64 {
    if let Some(i) = threads::entry(tid) {
        return set_priority(i, by, nice);
    }
    let values = [i64::from(by.euid), i64::from(by.capable), i64::from(nice)];
    elsewhere(tid, "nice", &values)
}

pub fn setpriority(which: u64, who: u64, prio: u64) -> i64 {
    if which > PRIO_USER {
        return -EINVAL;
    }
    let (by, nice) = (Caller::this(), (prio as i32).clamp(-20, 19));
    if which == PRIO_PROCESS {
        return set_one(who, by, nice);
    }
    // As the kernel: the last refusal, and success if any took it and none refused.
    let mut result = -ESRCH;
    for tid in named(which, who as u32) {
        match set_one(tid, by, nice) {
            0 if result == -ESRCH => result = 0,
            e if e != 0 && e != -ESRCH => result = e,
            _ => {}
        }
    }
    result
}

/// getpriority: the kernel answers `20 - nice`, always positive; of several, the highest.
pub fn getpriority(which: u64, who: u64) -> i64 {
    if which > PRIO_USER {
        return -EINVAL;
    }
    let one = |tid| get(tid).map(|s| i64::from(20 - s.nice));
    if which == PRIO_PROCESS {
        return one(who).unwrap_or_else(|e| e);
    }
    let all = named(which, who as u32);
    (all.into_iter().filter_map(|t| one(t).ok()).max()).unwrap_or(-ESRCH)
}

/// The entry of a thread of this process that a call names.
fn own_thread(tid: u64) -> Option<usize> {
    threads::entry(tid)
}

pub fn sched_setaffinity(pid: u64, size: u64, mask: u64) -> i64 {
    if mask == 0 && size != 0 {
        return -EFAULT;
    }
    // SAFETY: the guest passed `size` bytes; only the first 64 CPUs exist here.
    let wanted = unsafe { mem::read(mask, size.min(8) as usize) };
    let by = Caller::this();
    if let Some(i) = own_thread(pid) {
        return set_mask(i, by, wanted);
    }
    let values = [
        i64::from(by.euid),
        i64::from(by.capable),
        (wanted & 0xffff_ffff) as i64,
        (wanted >> 32) as i64,
    ];
    elsewhere(pid, "pin", &values)
}

pub fn sched_getaffinity(pid: u64, size: u64, mask: u64) -> i64 {
    if size < 8 || !size.is_multiple_of(8) {
        return -EINVAL;
    }
    let wanted = if let Some(i) = own_thread(pid) {
        info::thread_mask(threads::handle_at(i))
    } else {
        let half = |h| match elsewhere(pid, "mask", &[h]) {
            e if e < 0 => Err(e),
            v => Ok(v as u64),
        };
        match (half(0), half(1)) {
            (Ok(low), Ok(high)) => low | high << 32,
            (Err(e), _) | (_, Err(e)) => return e,
        }
    };
    if mask == 0 {
        return -EFAULT;
    }
    // SAFETY: mask has at least 8 bytes.
    unsafe { mem::write(mask, 8, wanted) };
    8
}

/// The slice of the fair scheduler (`sysctl_sched_base_slice`), in whole ticks of 1 ms.
fn fair_slice() -> u64 {
    let processors = u64::from(crate::cpusets::visible().count_ones()).clamp(1, 8);
    750_000 * u64::from(1 + processors.ilog2()) / 1_000_000 * 1_000_000
}

pub fn sched_rr_get_interval(pid: u64, interval: u64) -> i64 {
    if (pid as i32) < 0 {
        return -EINVAL;
    }
    let slice = match get(pid) {
        Ok(s) if s.policy == RR => RR_SLICE,
        Ok(s) if is_fair(s.policy) || s.policy == IDLE => fair_slice(),
        // Until it gives the processor up.
        Ok(_) => 0,
        Err(e) => return e,
    };
    if interval == 0 {
        return -EFAULT;
    }
    // SAFETY: the guest's `struct timespec`.
    unsafe {
        mem::write(interval, 8, slice / 1_000_000_000);
        mem::write(interval + 8, 8, slice % 1_000_000_000);
    }
    0
}
