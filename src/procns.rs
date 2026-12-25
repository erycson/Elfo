//! The links of `/proc/<pid>/ns` and the files of `/proc/<pid>/fdinfo`.

use crate::{files, ipcns, status, sysv, tree};

/// The inode numbers Linux gives the namespaces of the host (`include/linux/proc_ns.h`): those a
/// container shares with it.
const HOST: [(&str, u64); 8] = [
    ("cgroup", 0xEFFF_FFFB),
    ("ipc", 0xEFFF_FFFF),
    ("mnt", 0xF000_0000),
    ("net", 0xF000_0098),
    ("pid", 0xEFFF_FFFC),
    ("time", 0xEFFF_FFFA),
    ("user", 0xEFFF_FFFD),
    ("uts", 0xEFFF_FFFE),
];

/// The names in `/proc/<pid>/ns`.
pub const NAMES: [&str; 10] = [
    "cgroup",
    "ipc",
    "mnt",
    "net",
    "pid",
    "pid_for_children",
    "time",
    "time_for_children",
    "user",
    "uts",
];

/// A number for the namespace of kind `kind` that `key` stands for: the same for all that share
/// it.
fn derived(kind: &str, key: &str) -> u64 {
    let hash = kind
        .bytes()
        .chain([0])
        .chain(key.bytes())
        .fold(0xcbf2_9ce4_8422_2325u64, |h, c| {
            (h ^ u64::from(c)).wrapping_mul(0x0100_0000_01b3)
        });
    0xF000_1000 + hash % 0x0F00_0000
}

/// What `/proc/<pid>/ns/<name>` points to, of this process.
pub fn link(name: &str) -> Option<String> {
    if !NAMES.contains(&name) {
        return None;
    }
    let kind = name.strip_suffix("_for_children").unwrap_or(name);
    let host = || HOST.iter().find(|(k, _)| *k == kind).map(|(_, n)| *n);
    let container =
        status::current_id().map_or_else(|| tree::root().to_string(), |i| i.to_string());
    let shared = |var: &str| std::env::var(var).ok();
    let number = match kind {
        // Docker shares these two with the host.
        "user" | "time" => host()?,
        "pid" => {
            let joined =
                status::current_id().and_then(|i| status::all_fields(i).get("pid_mode").cloned());
            match joined.as_deref() {
                Some("host") => host()?,
                Some(mode) => {
                    let other = mode.strip_prefix("container:")?;
                    let id = crate::containers::running(other);
                    derived(kind, &id.map_or_else(|| other.into(), |i| i.to_string()))
                }
                None => derived(kind, &container),
            }
        }
        "net" => match shared(ipcns::VAR_NETNS) {
            Some(k) if k.ends_with("-host") => host()?,
            Some(k) => derived(kind, &k),
            None => derived(kind, &container),
        },
        "ipc" => match (sysv::ipc_namespace(), shared(ipcns::VAR_IPCNS)) {
            (0, Some(k)) if k.ends_with("-host") => host()?,
            (0, Some(k)) => derived(kind, &k),
            (0, None) => derived(kind, &container),
            (n, _) => derived(kind, &format!("{container}+{n}")),
        },
        "uts" => match sysv::uts_namespace() {
            0 => derived(kind, &container),
            n => derived(kind, &format!("{container}+{n}")),
        },
        _ => derived(kind, &container),
    };
    Some(format!("{kind}:[{number}]"))
}

/// The id, in mountinfo, of the mount the file called `name` is on. What is on no mount of the
/// container (pipes, sockets, anonymous inodes) gets one past those listed.
fn mount_id(name: &str) -> u64 {
    let text = files::mounts::mountinfo_text();
    let mounts = text.lines().filter_map(|l| {
        let mut f = l.split(' ');
        Some((f.next()?.parse::<u64>().ok()?, f.nth(3)?))
    });
    if !name.starts_with('/') {
        return mounts.map(|(id, _)| id).max().unwrap_or(0) + 1;
    }
    let under = |point: &str| {
        name.strip_prefix(point.trim_end_matches('/'))
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    // The longest point, and of two on the same one the later, which covers the earlier.
    mounts
        .filter(|(_, point)| under(point))
        .max_by_key(|(_, point)| point.len())
        .map_or(0, |(id, _)| id)
}

/// `/proc/<pid>/fdinfo/<n>` of this process (`fs/proc/fd.c`).
pub fn fdinfo(fd: u64) -> Option<String> {
    const O_CLOEXEC: u64 = 0o2000000;
    let name = files::fd_guest_name(fd)?;
    let mut flags = files::getfl(fd).ok()?;
    if files::cloexec(fd).ok()? {
        flags |= O_CLOEXEC;
    }
    // SEEK_CUR; what cannot seek is at 0.
    let pos = files::lseek(fd, 0, 1).max(0);
    let ino = files::fstat(fd).map_or(0, |s| s.ino);
    Some(format!(
        "pos:\t{pos}\nflags:\t0{flags:o}\nmnt_id:\t{}\nino:\t{ino}\n",
        mount_id(&name)
    ))
}
