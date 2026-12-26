//! Container resource limits that Windows has no cgroup for: ulimits, shm, swap, OOM, I/O.
//!
//! The values live in one flat key/value table (`Runtime`), filled from the manifest at start
//! and overlaid by `update` (through a file in the control folder). The guest sees them in
//! getrlimit/setrlimit, /proc/self/limits, /proc/self/oom_score_adj and /sys/fs/cgroup; the
//! loader enforces what it can (nofile, fsize, nproc, /dev/shm size, I/O rate).

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

pub const INFINITY: u64 = u64::MAX;

/// Linux resource names in RLIMIT_* order (index = resource number).
pub const RESOURCES: [&str; 16] = [
    "cpu",
    "fsize",
    "data",
    "stack",
    "core",
    "rss",
    "nproc",
    "nofile",
    "memlock",
    "as",
    "locks",
    "sigpending",
    "msgqueue",
    "nice",
    "rtprio",
    "rttime",
];

/// Text of /proc/self/limits for each resource: (label, unit).
const LABELS: [(&str, &str); 16] = [
    ("Max cpu time", "seconds"),
    ("Max file size", "bytes"),
    ("Max data size", "bytes"),
    ("Max stack size", "bytes"),
    ("Max core file size", "bytes"),
    ("Max resident set", "bytes"),
    ("Max processes", "processes"),
    ("Max open files", "files"),
    ("Max locked memory", "bytes"),
    ("Max address space", "bytes"),
    ("Max file locks", "locks"),
    ("Max pending signals", "signals"),
    ("Max msgqueue size", "bytes"),
    ("Max nice priority", ""),
    ("Max realtime priority", ""),
    ("Max realtime timeout", "us"),
];

/// Linux defaults: (soft, hard) for each resource.
fn default_of(r: usize) -> (u64, u64) {
    match r {
        3 => (8 << 20, INFINITY),
        4 => (0, INFINITY),
        6 => (INFINITY, INFINITY),
        7 => (1024, 524_288),
        8 => (8 << 20, 8 << 20),
        11 => {
            let n = max_threads() / 2;
            (n, n)
        }
        12 => (819_200, 819_200),
        13 | 14 => (0, 0),
        _ => (INFINITY, INFINITY),
    }
}

/// The threads the kernel gives a machine (`fork_init`): what takes an eighth of its memory with
/// stacks of 16 KiB. Half of it is what one user may have of pending signals.
pub fn max_threads() -> u64 {
    static THREADS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *THREADS.get_or_init(|| {
        let ram = crate::hostinfo::physical_memory();
        (ram / (8 * 16 * 1024)).clamp(20, 0x3fff_ffff)
    })
}

/// Resource number for a ulimit name (`nofile`, `RLIMIT_NOFILE`...).
pub fn resource_of(name: &str) -> Option<usize> {
    let n = name.to_ascii_lowercase();
    let n = n.strip_prefix("rlimit_").unwrap_or(&n);
    RESOURCES.iter().position(|r| *r == n)
}

/// Parsed `ulimits`: (resource, soft, hard). `-1` is unlimited.
pub fn parse_ulimit(name: &str, value: &str) -> Result<(usize, u64, u64), String> {
    let Some(r) = resource_of(name) else {
        return Err(format!("invalid ulimit type: {name}"));
    };
    let num = |t: &str| -> Result<u64, String> {
        let t = t.trim();
        if t == "-1" || t.eq_ignore_ascii_case("unlimited") {
            return Ok(INFINITY);
        }
        t.parse::<u64>()
            .map_err(|_| format!("invalid ulimit argument: {name}={value}"))
    };
    let (soft, hard) = match value.split_once(':') {
        Some((s, h)) => (num(s)?, num(h)?),
        None => {
            let v = num(value)?;
            (v, v)
        }
    };
    if soft > hard {
        return Err(format!(
            "ulimit soft limit must be less than or equal to hard limit: {soft} > {hard}"
        ));
    }
    Ok((r, soft, hard))
}

/// Everything configured for one container, as the flat table.
#[derive(Default, Debug, Clone, PartialEq)]
pub struct Limits {
    pub kv: BTreeMap<String, String>,
}

impl Limits {
    pub fn set(&mut self, key: &str, value: impl ToString) {
        self.kv.insert(key.to_string(), value.to_string());
    }
    pub fn add(&mut self, key: &str, value: impl ToString) {
        let e = self.kv.entry(key.to_string()).or_default();
        if !e.is_empty() {
            e.push(';');
        }
        e.push_str(&value.to_string());
    }
    pub fn get(&self, key: &str) -> Option<&str> {
        self.kv.get(key).map(String::as_str)
    }
    pub fn num(&self, key: &str) -> Option<i64> {
        self.get(key)?.parse().ok()
    }
    /// Items added with `add`.
    pub fn list(&self, key: &str) -> Vec<&str> {
        self.get(key)
            .map(|v| v.split(';').filter(|s| !s.is_empty()).collect())
            .unwrap_or_default()
    }

    /// Cross-checks, with the errors the Docker daemon gives.
    pub fn validate(&self) -> Result<(), String> {
        let mem = self.num("memory").filter(|m| *m > 0);
        if let Some(sw) = self.num("memswap") {
            if mem.is_none() && sw > 0 {
                return Err(
                    "You should always set the Memory limit when using Memoryswap limit, see usage"
                        .into(),
                );
            }
            if let Some(m) = mem
                && sw > 0
                && sw < m
            {
                return Err(
                    "Minimum memoryswap limit should be larger than memory limit, see usage".into(),
                );
            }
        }
        if let (Some(r), Some(m)) = (self.num("reservation"), mem)
            && r > m
        {
            return Err(
                "Minimum memory limit can not be less than memory reservation limit, see usage"
                    .into(),
            );
        }
        if let Some(s) = self.num("swappiness")
            && !(-1..=100).contains(&s)
        {
            return Err(format!(
                "invalid value: {s}, valid memory swappiness range is 0-100"
            ));
        }
        if let Some(s) = self.num("oom_score_adj")
            && !(-1000..=1000).contains(&s)
        {
            return Err(format!(
                "Invalid value {s}, range for oom score adj is [-1000, 1000]"
            ));
        }
        if let Some(w) = self.num("blkio_weight")
            && w != 0
            && !(10..=1000).contains(&w)
        {
            return Err("Range of blkio weight is from 10 to 1000".into());
        }
        for d in self.list("blkio_weight_device") {
            let w: i64 = d
                .rsplit_once(':')
                .and_then(|x| x.1.parse().ok())
                .unwrap_or(0);
            if w != 0 && !(10..=1000).contains(&w) {
                return Err("Range of blkio weight is from 10 to 1000".into());
            }
        }
        if let (Some(rt), Some(p)) = (self.num("rt_runtime"), self.num("rt_period"))
            && p > 0
            && rt > p
        {
            return Err("cpu real-time runtime cannot be higher than cpu real-time period".into());
        }
        if let Some(m) = self.get("cpuset_mems") {
            mems(m)?;
        }
        Ok(())
    }

    /// Warnings Docker itself prints (the run goes on).
    pub fn warnings(&self) -> Vec<String> {
        let mut w = Vec::new();
        if self.get("oom_kill_disable") == Some("true") && self.num("memory").unwrap_or(0) <= 0 {
            w.push(
                "OOM killer is disabled for the container, but no memory limit is set, this can result in the system running out of memory.".into(),
            );
        }
        // As on a cgroup v2 host, which has no real-time group scheduling.
        for (key, what) in [("rt_period", "period"), ("rt_runtime", "runtime")] {
            if self.num(key).is_some_and(|v| v > 0) {
                w.push(format!(
                    "Your kernel does not support CPU real-time {what}. Cpu real-time {what} discarded."
                ));
            }
        }
        if self.get("kernel_memory").is_some() {
            w.push(
                "Your kernel does not support kernel memory limit. Limitation discarded.".into(),
            );
        }
        w
    }
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetNumaHighestNodeNumber(highest: *mut u32) -> i32;
}

/// The memory nodes of the machine above node 0.
fn highest_node() -> usize {
    let mut n = 0u32;
    // SAFETY: valid output.
    unsafe { GetNumaHighestNodeNumber(&mut n) };
    (n as usize).min(63)
}

/// The nodes of a `0-1,3` list of `--cpuset-mems`, a bit each.
pub fn mems(text: &str) -> Result<u64, String> {
    let highest = highest_node();
    let available = match highest {
        0 => "0".to_string(),
        n => format!("0-{n}"),
    };
    let mut nodes = 0u64;
    for part in text.split(',') {
        let (a, b) = part.split_once('-').unwrap_or((part, part));
        let (Ok(a), Ok(b)) = (a.trim().parse::<usize>(), b.trim().parse::<usize>()) else {
            return Err(format!("Invalid value {text} for cpuset mems"));
        };
        if a > b || b > highest {
            return Err(format!(
                "Requested memory nodes are not available - requested {text}, available: {available}"
            ));
        }
        nodes |= (a..=b).fold(0, |m, n| m | 1u64 << n);
    }
    Ok(nodes)
}

/// The nodes `cpuset_mems` keeps the container's memory on, 0 for any.
static NODES: AtomicU64 = AtomicU64::new(0);

/// The node for the next allocation, taken in turn; `None` for the system's choice.
pub fn memory_node() -> Option<u32> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nodes = NODES.load(Relaxed);
    if nodes == 0 {
        return None;
    }
    let mut left = NEXT.fetch_add(1, Relaxed) % u64::from(nodes.count_ones());
    (0..64).find(|n| {
        nodes >> n & 1 != 0 && {
            let found = left == 0;
            left = left.wrapping_sub(1);
            found
        }
    })
}

// ---- runtime (inside the container) ----------------------------------------------------

struct Runtime {
    kv: BTreeMap<String, String>,
    /// Current (soft, hard) for each resource.
    rlimits: [(u64, u64); 16],
    /// Read and write throttle, and the block I/O weight.
    io: [Rate; 2],
    weight: u64,
    stamp: Option<std::time::SystemTime>,
}

/// Bytes and operations allowed per second (0 = free), window start and used.
struct Rate {
    bps: u64,
    iops: u64,
    window: Instant,
    used_bytes: u64,
    used_ops: u64,
}

fn rate(kv: &BTreeMap<String, String>, direction: &str) -> Rate {
    Rate {
        bps: rate_of(kv, &[&format!("{direction}_bps"), "io_max_bandwidth"]),
        iops: rate_of(kv, &[&format!("{direction}_iops"), "io_max_iops"]),
        window: Instant::now(),
        used_bytes: 0,
        used_ops: 0,
    }
}

/// The containers see one disk, so its entry of `weight_device` replaces `weight`.
fn weight_of(kv: &BTreeMap<String, String>) -> u64 {
    let device = kv.get("blkio_weight_device").and_then(|v| {
        v.split(';')
            .find_map(|d| d.rsplit_once(':')?.1.parse::<u64>().ok())
    });
    device
        .or_else(|| kv.get("blkio_weight")?.parse().ok())
        .filter(|w| *w > 0)
        .unwrap_or(crate::blkio::DEFAULT_WEIGHT)
}

static RT: Mutex<Option<Runtime>> = Mutex::new(None);

fn rate_of(kv: &BTreeMap<String, String>, keys: &[&str]) -> u64 {
    let mut best = 0u64;
    for k in keys {
        for item in kv.get(*k).map(String::as_str).unwrap_or("").split(';') {
            if let Some((_, r)) = item.rsplit_once(':')
                && let Ok(r) = r.parse::<u64>()
                && r > 0
            {
                best = if best == 0 { r } else { best.min(r) };
            }
        }
        if let Some(r) = kv
            .get(&format!("{k}_all"))
            .and_then(|v| v.parse::<u64>().ok())
            && r > 0
        {
            best = if best == 0 { r } else { best.min(r) };
        }
    }
    best
}

fn build(kv: BTreeMap<String, String>, old: Option<&Runtime>) -> Runtime {
    // A single node needs no choosing.
    let nodes = match kv.get("cpuset_mems") {
        Some(m) if highest_node() > 0 => mems(m).unwrap_or(0),
        _ => 0,
    };
    NODES.store(nodes, Relaxed);
    // In the container's table, so that an `update` reaches every process of it.
    crate::tree::set_pids_max(kv.get("pids").and_then(|v| v.parse().ok()));
    let mut rl = [(0, 0); 16];
    for (i, slot) in rl.iter_mut().enumerate() {
        *slot = default_of(i);
    }
    for item in kv
        .get("ulimits")
        .map(String::as_str)
        .unwrap_or("")
        .split(';')
    {
        if let Some((n, v)) = item.split_once('=')
            && let Ok((r, s, h)) = parse_ulimit(n, v)
        {
            rl[r] = (s, h);
        }
    }
    // What the guest changed itself (setrlimit) survives an `update`.
    if let Some(o) = old {
        for (i, slot) in rl.iter_mut().enumerate() {
            if o.rlimits[i] != default_of(i)
                && !kv.get("ulimits").is_some_and(|u| {
                    u.split(';').any(|x| {
                        x.split_once('=')
                            .is_some_and(|(n, _)| resource_of(n) == Some(i))
                    })
                })
            {
                *slot = o.rlimits[i];
            }
        }
    }
    Runtime {
        io: [rate(&kv, "read"), rate(&kv, "write")],
        weight: weight_of(&kv),
        kv,
        rlimits: rl,
        stamp: old.and_then(|o| o.stamp),
    }
}

/// Starts the table with the manifest's values.
pub fn init(l: &Limits) {
    let rt = build(l.kv.clone(), None);
    *RT.lock().expect("limits mutex poisoned") = Some(rt);
}

fn with<T>(f: impl FnOnce(&mut Runtime) -> T) -> Option<T> {
    RT.lock().expect("limits mutex poisoned").as_mut().map(f)
}

/// Value of a key of the table.
pub fn get(key: &str) -> Option<String> {
    with(|r| r.kv.get(key).cloned()).flatten()
}

pub fn num(key: &str) -> Option<i64> {
    get(key)?.parse().ok()
}

/// Sets a runtime value (what a guest wrote to /proc/sys).
pub fn put(key: &str, value: &str) {
    with(|r| r.kv.insert(key.to_string(), value.to_string()));
}

/// All the keys (for /sys/fs/cgroup).
pub fn all() -> BTreeMap<String, String> {
    with(|r| r.kv.clone()).unwrap_or_default()
}

/// Current limit of a resource.
pub fn rlimit(resource: u64) -> (u64, u64) {
    let i = resource as usize;
    if i >= 16 {
        return (INFINITY, INFINITY);
    }
    with(|r| r.rlimits[i]).unwrap_or_else(|| default_of(i))
}

/// setrlimit: a process without privilege cannot raise the hard limit.
pub fn set_rlimit(resource: u64, soft: u64, hard: u64, root: bool) -> Result<(), i64> {
    const EINVAL: i64 = 22;
    const EPERM: i64 = 1;
    let i = resource as usize;
    if i >= 16 || soft > hard {
        return Err(EINVAL);
    }
    let (_, cur_hard) = rlimit(resource);
    if hard > cur_hard && !root {
        return Err(EPERM);
    }
    // A program run by itself has no table from a container; it sets its limits all the same.
    RT.lock()
        .expect("limits mutex poisoned")
        .get_or_insert_with(|| build(BTreeMap::new(), None))
        .rlimits[i] = (soft, hard);
    if i == 11 {
        crate::tree::set_sigpending_limit(soft);
    }
    Ok(())
}

/// Soft limit of nofile (descriptors).
pub fn nofile() -> usize {
    let s = rlimit(7).0;
    if s == INFINITY {
        usize::MAX
    } else {
        s as usize
    }
}

/// Soft limit of fsize (largest file, bytes).
pub fn fsize() -> u64 {
    rlimit(1).0
}

/// Soft limit of nproc.
pub fn nproc() -> u64 {
    rlimit(6).0
}

/// /proc/self/limits.
pub fn limits_text() -> String {
    limits_as(|i| rlimit(i as u64))
}

/// What the container started with, which its init keeps.
pub fn first_limits_text() -> String {
    let first = build(all(), None).rlimits;
    limits_as(|i| first[i])
}

fn limits_as(of: impl Fn(usize) -> (u64, u64)) -> String {
    let mut s = format!(
        "{:<26}{:<21}{:<21}{}\n",
        "Limit", "Soft Limit", "Hard Limit", "Units"
    );
    for (i, (label, unit)) in LABELS.iter().enumerate() {
        let (a, b) = of(i);
        let t = |v: u64| {
            if v == INFINITY {
                "unlimited".to_string()
            } else {
                v.to_string()
            }
        };
        s.push_str(&format!("{label:<26}{:<21}{:<21}{unit}\n", t(a), t(b)));
    }
    s
}

/// `oom_score_adj` of process `real`.
pub fn oom_score_adj(real: u32) -> i64 {
    crate::tree::oom_score_adj(real)
        .or_else(|| num("oom_score_adj"))
        .unwrap_or(0)
}

/// Write to /proc/<pid>/oom_score_adj: raising is free, lowering below the value the container
/// started with needs CAP_SYS_RESOURCE, which Docker does not give (EACCES).
pub fn set_oom_score_adj(real: u32, v: i64) -> Result<(), i64> {
    if !(-1000..=1000).contains(&v) {
        return Err(22);
    }
    let floor = num("oom_score_adj").unwrap_or(0);
    if v < floor && !crate::caps::has(24) {
        return Err(13);
    }
    if !crate::tree::set_oom_score_adj(real, v) {
        return Err(3);
    }
    publish_oom_score_adj(real);
    Ok(())
}

/// Tells the OOM killer, which runs outside, what it cannot see by itself: what this process
/// asked for and where it records what was written and freed. A forked child tells it again
/// under its own pid.
pub fn publish_to_oom_killer() {
    if std::env::var_os(crate::status::VAR_CTL).is_none() {
        return;
    }
    let memory = num("memory").is_some_and(|m| m > 0);
    crate::charge::enable(memory);
    if memory && crate::charge::publish() {
        say_where_the_account_is();
    }
    publish_oom_score_adj(std::process::id());
}

/// The OOM killer adds up what this container uses. `update` may have set the limit since this
/// process started, which then says where its record is.
pub fn oom_killer_counts() -> bool {
    if num("memory").is_none_or(|m| m <= 0) {
        return false;
    }
    if !crate::charge::on() {
        publish_to_oom_killer();
    }
    crate::charge::on()
}

fn say_where_the_account_is() {
    let file = crate::status::ctl_dir().join(format!("elfo-account-{}", std::process::id()));
    let _ = std::fs::write(file, (&raw const crate::charge::ACCOUNT).addr().to_string());
}

/// Makes sure the OOM killer can hear this process: without a limit nobody had told it before.
/// False when there is none.
pub fn reach_oom_killer() -> bool {
    if std::env::var_os(crate::status::VAR_CTL).is_none() {
        return false;
    }
    crate::charge::publish();
    say_where_the_account_is();
    true
}

/// `--oom-kill-disable`. Asked where the lock may be this very thread's: then it is not known.
pub fn waits_for_memory() -> bool {
    (RT.try_lock().ok())
        .and_then(|r| Some(r.as_ref()?.kv.get("oom_kill_disable")? == "true"))
        .unwrap_or(false)
}

fn publish_oom_score_adj(real: u32) {
    if std::env::var_os(crate::status::VAR_CTL).is_some()
        && let Some(v) = crate::tree::oom_score_adj(real)
    {
        let file = crate::status::ctl_dir().join(format!("elfo-adj-{real}"));
        let _ = crate::oom::rewrite(&file, &v.to_string());
    }
}

/// Where the container's `tmpfs` mounts are (`tmpfs`, `--tmpfs`).
pub fn tmpfs_mounts() -> Vec<String> {
    with(|r| {
        r.kv.keys()
            .filter_map(|k| k.strip_prefix("tmpfsown:"))
            .map(str::to_string)
            .collect()
    })
    .unwrap_or_default()
}

/// Size of /dev/shm (Docker's default is 64 MiB).
pub fn shm_size() -> u64 {
    num("shm").map_or(64 << 20, |v| v as u64)
}

/// Waits what the I/O limits ask for `bytes` of one disk operation: the rate of its direction
/// (device-*-bps/iops, io-max*), then the container's share by weight.
pub fn throttle(bytes: u64, write: bool) {
    let (wait, weight) = with(|r| {
        let weight = r.weight;
        let r = &mut r.io[usize::from(write)];
        if r.bps == 0 && r.iops == 0 {
            return (Duration::ZERO, weight);
        }
        let now = Instant::now();
        if now.duration_since(r.window) >= Duration::from_secs(1) {
            r.window = now;
            r.used_bytes = 0;
            r.used_ops = 0;
        }
        r.used_bytes += bytes;
        r.used_ops += 1;
        let mut over = Duration::ZERO;
        if r.bps > 0 && r.used_bytes > r.bps {
            over = over.max(Duration::from_secs_f64(
                (r.used_bytes - r.bps) as f64 / r.bps as f64,
            ));
        }
        if r.iops > 0 && r.used_ops > r.iops {
            over = over.max(Duration::from_secs_f64(
                (r.used_ops - r.iops) as f64 / r.iops as f64,
            ));
        }
        (over.min(Duration::from_secs(2)), weight)
    })
    .unwrap_or((Duration::ZERO, crate::blkio::DEFAULT_WEIGHT));
    if !wait.is_zero() {
        std::thread::sleep(wait);
    }
    crate::blkio::share(bytes, weight);
}

/// `elfo-limits-<id>` in the control folder: the whole table after an `update`.
pub fn encode(kv: &BTreeMap<String, String>) -> String {
    kv.iter().map(|(k, v)| format!("{k}={v}\n")).collect()
}

pub fn decode(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// Reloads the table when `path` changed (called by the control thread).
pub fn reload(path: &std::path::Path) {
    let Ok(m) = std::fs::metadata(path).and_then(|m| m.modified()) else {
        return;
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    let mut g = RT.lock().expect("limits mutex poisoned");
    let Some(old) = g.as_ref() else { return };
    if old.stamp == Some(m) {
        return;
    }
    let mut next = build(decode(&text), Some(old));
    next.stamp = Some(m);
    *g = Some(next);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ulimit_parse() {
        assert_eq!(parse_ulimit("nofile", "20:40").unwrap(), (7, 20, 40));
        assert_eq!(parse_ulimit("core", "-1").unwrap(), (4, INFINITY, INFINITY));
        assert!(parse_ulimit("nofile", "50:40").is_err());
        assert!(parse_ulimit("bogus", "1").is_err());
    }

    #[test]
    fn docker_errors() {
        let mut l = Limits::default();
        l.set("memswap", 100);
        assert!(l.validate().unwrap_err().contains("always set the Memory"));
        l.set("memory", 200);
        assert!(l.validate().unwrap_err().contains("Minimum memoryswap"));
        l.set("memswap", 400);
        l.set("reservation", 300);
        assert!(l.validate().unwrap_err().contains("memory reservation"));
        l.set("reservation", 100);
        l.set("oom_score_adj", 2000);
        assert!(l.validate().is_err());
        l.set("oom_score_adj", 10);
        assert!(l.validate().is_ok());
    }

    #[test]
    fn table_roundtrip() {
        let mut l = Limits::default();
        l.add("ulimits", "nofile=10:20");
        init(&l);
        assert_eq!(rlimit(7), (10, 20));
        assert!(set_rlimit(7, 5, 30, false).is_err());
        assert!(set_rlimit(7, 5, 15, false).is_ok());
        assert_eq!(rlimit(7), (5, 15));
        assert!(limits_text().contains("Max open files"));
    }
}
