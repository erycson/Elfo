//! Linux capabilities of the container, as Docker sets them: the default set, `cap_add`,
//! `cap_drop` and `privileged`. The loader keeps the sets and answers `capget`/`capset`, `prctl` and
//! `/proc/self/status`. A process is only checked against them where Windows has no check of its own.

use crate::limits::{self, Limits};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

pub const NAMES: [&str; 41] = [
    "CHOWN",
    "DAC_OVERRIDE",
    "DAC_READ_SEARCH",
    "FOWNER",
    "FSETID",
    "KILL",
    "SETGID",
    "SETUID",
    "SETPCAP",
    "LINUX_IMMUTABLE",
    "NET_BIND_SERVICE",
    "NET_BROADCAST",
    "NET_ADMIN",
    "NET_RAW",
    "IPC_LOCK",
    "IPC_OWNER",
    "SYS_MODULE",
    "SYS_RAWIO",
    "SYS_CHROOT",
    "SYS_PTRACE",
    "SYS_PACCT",
    "SYS_ADMIN",
    "SYS_BOOT",
    "SYS_NICE",
    "SYS_RESOURCE",
    "SYS_TIME",
    "SYS_TTY_CONFIG",
    "MKNOD",
    "LEASE",
    "AUDIT_WRITE",
    "AUDIT_CONTROL",
    "SETFCAP",
    "MAC_OVERRIDE",
    "MAC_ADMIN",
    "SYSLOG",
    "WAKE_ALARM",
    "BLOCK_SUSPEND",
    "AUDIT_READ",
    "PERFMON",
    "BPF",
    "CHECKPOINT_RESTORE",
];

pub const ALL: u64 = (1 << 41) - 1;
/// What Docker gives a container without `--privileged`.
pub const DEFAULT: u64 = 0xa804_25fb;

fn bit(name: &str) -> Option<u64> {
    let n = name.trim().to_ascii_uppercase();
    let n = n.strip_prefix("CAP_").unwrap_or(&n);
    NAMES.iter().position(|x| *x == n).map(|i| 1 << i)
}

/// Bounding set from `cap_add`, `cap_drop` and `privileged`; errors are the daemon's.
pub fn bounding(l: &Limits) -> Result<u64, String> {
    let mut set = if l.get("privileged") == Some("1") {
        ALL
    } else {
        DEFAULT
    };
    for n in l.list("cap_drop") {
        if n.eq_ignore_ascii_case("ALL") {
            set = 0;
        } else {
            set &= !bit(n).ok_or_else(|| format!("Unknown capability to drop: \"{n}\""))?;
        }
    }
    for n in l.list("cap_add") {
        if n.eq_ignore_ascii_case("ALL") {
            set = ALL;
        } else {
            set |= bit(n).ok_or_else(|| format!("Unknown capability to add: \"{n}\""))?;
        }
    }
    Ok(set)
}

static BOUND: AtomicU64 = AtomicU64::new(DEFAULT);
static EFFECTIVE: AtomicU64 = AtomicU64::new(DEFAULT);
static PERMITTED: AtomicU64 = AtomicU64::new(DEFAULT);
static INHERIT: AtomicU64 = AtomicU64::new(0);
static NO_NEW_PRIVS: AtomicU64 = AtomicU64::new(0);

/// Starts the sets: root holds the whole bounding set; any other user, nothing.
pub fn init() {
    let b = limits::get("cap_bnd")
        .and_then(|v| u64::from_str_radix(&v, 16).ok())
        .unwrap_or(DEFAULT);
    BOUND.store(b, Relaxed);
    let own = if crate::cred::euid() == 0 { b } else { 0 };
    EFFECTIVE.store(own, Relaxed);
    PERMITTED.store(own, Relaxed);
    NO_NEW_PRIVS.store(u64::from(limits::get("no_new_privs").is_some()), Relaxed);
}

/// The caps lines of /proc/self/status.
pub fn status_lines() -> String {
    format!(
        "CapInh:\t{:016x}\nCapPrm:\t{:016x}\nCapEff:\t{:016x}\nCapBnd:\t{:016x}\nCapAmb:\t{:016x}\nNoNewPrivs:\t{}\n",
        INHERIT.load(Relaxed),
        PERMITTED.load(Relaxed),
        EFFECTIVE.load(Relaxed),
        BOUND.load(Relaxed),
        0,
        NO_NEW_PRIVS.load(Relaxed)
    )
}

/// True if the process holds the capability (by name index).
pub fn has(cap: usize) -> bool {
    EFFECTIVE.load(Relaxed) >> cap & 1 == 1
}

const EPERM: i64 = 1;
const EINVAL: i64 = 22;
const EFAULT: i64 = 14;
const VERSION_3: u32 = 0x2008_0522;

/// capget(header, data): two 32-bit words per set.
pub fn capget(header: u64, data: u64) -> i64 {
    if header == 0 {
        return -EFAULT;
    }
    // SAFETY: the guest's cap_user_header_t.
    let version = unsafe { crate::mem::read(header, 4) } as u32;
    if version != VERSION_3 {
        // SAFETY: same header: the kernel writes back the version it speaks.
        unsafe { crate::mem::write(header, 4, u64::from(VERSION_3)) };
        return if data == 0 { 0 } else { -EINVAL };
    }
    if data == 0 {
        return 0;
    }
    let sets = [
        EFFECTIVE.load(Relaxed),
        PERMITTED.load(Relaxed),
        INHERIT.load(Relaxed),
    ];
    for half in 0..2u64 {
        for (k, s) in sets.iter().enumerate() {
            let at = data + 12 * half + 4 * k as u64;
            // SAFETY: two cap_user_data_t structs of three words.
            unsafe { crate::mem::write(at, 4, (s >> (32 * half)) & 0xffff_ffff) };
        }
    }
    0
}

/// capset(header, data): only what the permitted and bounding sets allow.
pub fn capset(header: u64, data: u64) -> i64 {
    if header == 0 || data == 0 {
        return -EFAULT;
    }
    // SAFETY: the guest's header and data.
    let version = unsafe { crate::mem::read(header, 4) } as u32;
    if version != VERSION_3 {
        // SAFETY: same header.
        unsafe { crate::mem::write(header, 4, u64::from(VERSION_3)) };
        return -EINVAL;
    }
    let mut want = [0u64; 3];
    for half in 0..2u64 {
        for (k, w) in want.iter_mut().enumerate() {
            let at = data + 12 * half + 4 * k as u64;
            // SAFETY: two cap_user_data_t structs of three words.
            *w |= unsafe { crate::mem::read(at, 4) } << (32 * half);
        }
    }
    let (eff, prm, inh) = (want[0], want[1], want[2]);
    let (old_prm, bound) = (PERMITTED.load(Relaxed), BOUND.load(Relaxed));
    if prm & !old_prm != 0 || eff & !prm != 0 || inh & !(INHERIT.load(Relaxed) | bound) != 0 {
        return -EPERM;
    }
    EFFECTIVE.store(eff, Relaxed);
    PERMITTED.store(prm, Relaxed);
    INHERIT.store(inh, Relaxed);
    0
}

/// PR_CAPBSET_READ / PR_CAPBSET_DROP / PR_{GET,SET}_NO_NEW_PRIVS; None for other options.
pub fn prctl(option: u64, arg: u64) -> Option<i64> {
    match option {
        23 => Some(if arg >= 41 {
            -EINVAL
        } else {
            (BOUND.load(Relaxed) >> arg & 1) as i64
        }),
        24 => Some(if arg >= 41 {
            -EINVAL
        } else if !has(8) {
            -EPERM
        } else {
            BOUND.fetch_and(!(1 << arg), Relaxed);
            0
        }),
        38 => {
            if arg == 1 {
                NO_NEW_PRIVS.store(1, Relaxed);
            }
            Some(if arg > 1 { -EINVAL } else { 0 })
        }
        39 => Some(NO_NEW_PRIVS.load(Relaxed) as i64),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sets_follow_docker() {
        let mut l = Limits::default();
        assert_eq!(bounding(&l).unwrap(), 0xa804_25fb);
        l.add("cap_add", "SYS_ADMIN");
        l.add("cap_drop", "cap_chown");
        assert_eq!(bounding(&l).unwrap(), (0xa804_25fb | 1 << 21) & !1);
        l.set("privileged", "1");
        assert_eq!(bounding(&l).unwrap(), ALL & !1);
        let mut l = Limits::default();
        l.add("cap_drop", "ALL");
        l.add("cap_add", "NET_ADMIN");
        assert_eq!(bounding(&l).unwrap(), 1 << 12);
        l.add("cap_add", "NOPE");
        assert!(bounding(&l).unwrap_err().contains("Unknown capability"));
    }
}
