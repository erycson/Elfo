//! The mount table of the guest, the one Docker gives a container: what `/proc/mounts`,
//! `/proc/self/mountinfo`, `statfs` and `st_dev` answer from.

use std::path::PathBuf;
use std::sync::OnceLock;
use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

/// The device of the volumes, the binds and the files Docker mounts: one host disk (8:1).
const DEV_DISK: u64 = 0x801;

const ST_RDONLY: u64 = 0x1;
const ST_NOSUID: u64 = 0x2;
const ST_NODEV: u64 = 0x4;
const ST_NOEXEC: u64 = 0x8;
const ST_VALID: u64 = 0x20;
const ST_RELATIME: u64 = 0x1000;

enum Space {
    /// A virtual file system: no blocks, which `df` leaves out.
    Empty,
    /// The host disk that holds this path.
    Disk(PathBuf),
    /// A `tmpfs` of this size (the size of the namespace for /dev/shm comes from `tmpfs_space`).
    Sized(u64),
    /// A RAM prefix of `ELFO_TMPFS`.
    Ram,
    /// The file system of an NFS server.
    Nfs,
}

pub struct Mount {
    pub point: String,
    source: String,
    kind: &'static str,
    options: String,
    /// `st_dev` of what is under the mount; 0 leaves what the file itself says.
    pub dev: u64,
    space: Space,
}

/// What `statfs` answers.
pub struct Statfs {
    pub magic: u64,
    pub total: u64,
    pub free: u64,
    pub flags: u64,
}

static TABLE: OnceLock<Vec<Mount>> = OnceLock::new();

/// The NFS volumes: point, source, type and options.
static NFS: std::sync::Mutex<Vec<[String; 4]>> = std::sync::Mutex::new(Vec::new());

/// Lists an NFS volume, before the guest starts.
pub fn add_nfs(point: &str, source: &str, kind: &str, options: &str) {
    let line = [point, source, kind, options].map(str::to_string);
    NFS.lock().expect("nfs mounts").push(line);
}

fn mount(
    source: &str,
    point: &str,
    kind: &'static str,
    options: &str,
    dev: u64,
    space: Space,
) -> Mount {
    Mount {
        point: point.to_string(),
        source: source.to_string(),
        kind,
        options: options.to_string(),
        dev,
        space,
    }
}

/// A later mount on the same point hides the earlier one.
fn add(all: &mut Vec<Mount>, m: Mount) {
    all.retain(|o| o.point != m.point);
    all.push(m);
}

pub fn physical() -> u64 {
    memory().ullTotalPhys
}

fn memory() -> MEMORYSTATUSEX {
    let mut m = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        // SAFETY: a structure of integers only.
        ..unsafe { std::mem::zeroed() }
    };
    // SAFETY: the length is set; the call only fills the structure.
    unsafe { GlobalMemoryStatusEx(&mut m) };
    m
}

fn build() -> Vec<Mount> {
    let prefixes = super::tmpfs_prefixes();
    // A container has its whole root in RAM; a lone program sees the host folder it lives in.
    let image = prefixes.iter().any(|p| p == "/");
    let mut all = Vec::new();
    let read_only = super::READ_ONLY.get().is_some();
    let host = super::guest_root_host();
    let rw = if read_only { "ro" } else { "rw" };
    if image {
        add(
            &mut all,
            mount(
                "overlay",
                "/",
                "overlay",
                &format!("{rw},relatime"),
                super::meta::DEV_RAM,
                Space::Disk(crate::store::home()),
            ),
        );
    } else {
        add(
            &mut all,
            mount("elfo", "/", "elfo", rw, 0, Space::Disk(host)),
        );
    }
    let fixed = "rw,nosuid,nodev,noexec,relatime";
    let locked = "ro,nosuid,nodev,noexec,relatime";
    add(
        &mut all,
        mount(
            "proc",
            "/proc",
            "proc",
            fixed,
            super::meta::DEV_PROC,
            Space::Empty,
        ),
    );
    if image {
        for m in [
            mount(
                "tmpfs",
                "/dev",
                "tmpfs",
                "rw,nosuid,size=65536k,mode=755",
                5,
                Space::Sized(64 << 20),
            ),
            mount(
                "devpts",
                "/dev/pts",
                "devpts",
                "rw,nosuid,noexec,relatime,gid=5,mode=620,ptmxmode=666",
                6,
                Space::Empty,
            ),
            mount("sysfs", "/sys", "sysfs", locked, 7, Space::Empty),
            mount(
                "cgroup",
                "/sys/fs/cgroup",
                "cgroup2",
                locked,
                8,
                Space::Empty,
            ),
            mount("mqueue", "/dev/mqueue", "mqueue", fixed, 9, Space::Empty),
        ] {
            add(&mut all, m);
        }
    }
    let shm = super::tmpfs_space("/dev/shm").map_or(64 << 20, |(size, _)| size);
    add(
        &mut all,
        mount(
            "shm",
            "/dev/shm",
            "tmpfs",
            &format!("{fixed},size={}k", shm >> 10),
            10,
            Space::Sized(shm),
        ),
    );
    if image {
        for point in ["/etc/resolv.conf", "/etc/hostname", "/etc/hosts"] {
            add(
                &mut all,
                mount(
                    "/dev/sda1",
                    point,
                    "ext4",
                    "rw,relatime",
                    DEV_DISK,
                    Space::Disk(crate::store::home()),
                ),
            );
        }
    }
    for (i, point) in crate::limits::tmpfs_mounts().iter().enumerate() {
        let size = crate::limits::num(&format!("tmpfs:{point}")).map(|n| n as u64);
        let mut options = fixed.to_string();
        if let Some(n) = size {
            options.push_str(&format!(",size={}k", n >> 10));
        }
        add(
            &mut all,
            mount(
                "tmpfs",
                point,
                "tmpfs",
                &options,
                super::meta::DEV_TMPFS + i as u64,
                Space::Sized(size.unwrap_or_else(|| physical() / 2)),
            ),
        );
    }
    for (i, p) in prefixes.iter().filter(|p| *p != "/").enumerate() {
        if all.iter().all(|m| m.point != *p) {
            let dev = 0x200 + i as u64;
            add(
                &mut all,
                mount("tmpfs", p, "tmpfs", "rw,relatime", dev, Space::Ram),
            );
        }
    }
    for (i, v) in super::VOLUMES.get().into_iter().flatten().enumerate() {
        let mode = if v.only_read { "ro" } else { "rw" };
        let host = v.host.to_string_lossy();
        // A volume on a share is a cifs mount of its own.
        let (source, kind, dev) = match host.strip_prefix(r"\\").filter(|h| !h.starts_with('?')) {
            Some(share) => (
                format!("//{}", share.replace('\\', "/")),
                "cifs",
                0x300 + i as u64,
            ),
            None => ("/dev/sda1".to_string(), "ext4", DEV_DISK),
        };
        add(
            &mut all,
            mount(
                &source,
                &v.guest,
                kind,
                &format!("{mode},relatime"),
                dev,
                Space::Disk(v.host.clone()),
            ),
        );
    }
    for (i, [point, source, kind, options]) in NFS.lock().expect("nfs mounts").iter().enumerate() {
        let kind = if kind == "nfs4" { "nfs4" } else { "nfs" };
        let dev = 0x400 + i as u64;
        add(
            &mut all,
            mount(source, point, kind, options, dev, Space::Nfs),
        );
    }
    all
}

fn table() -> &'static [Mount] {
    TABLE.get_or_init(build)
}

fn under(path: &str, point: &str) -> bool {
    point == "/"
        || path
            .strip_prefix(point)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// The mount that holds `path`.
fn holding(path: &str) -> &'static Mount {
    table()
        .iter()
        .filter(|m| under(path, &m.point))
        .max_by_key(|m| m.point.len())
        .unwrap_or(&table()[0])
}

/// `st_dev` of `path`, or 0 to keep the file's own.
pub fn dev(path: &str) -> u64 {
    if path.starts_with('/') {
        holding(path).dev
    } else {
        0
    }
}

/// Whether something is mounted exactly there.
pub fn is_point(path: &str) -> bool {
    table().iter().any(|m| m.point == path)
}

fn flags(options: &str) -> u64 {
    options.split(',').fold(ST_VALID, |f, o| {
        f | match o {
            "ro" => ST_RDONLY,
            "nosuid" => ST_NOSUID,
            "nodev" => ST_NODEV,
            "noexec" => ST_NOEXEC,
            "relatime" => ST_RELATIME,
            _ => 0,
        }
    })
}

/// Total and available bytes of the disk that holds `path`; the current folder answers for
/// what the container may not ask about.
fn disk(path: &std::path::Path) -> Option<(u64, u64)> {
    [path, std::path::Path::new(".")].iter().find_map(|p| {
        let wide: Vec<u16> = p.to_string_lossy().encode_utf16().chain([0]).collect();
        let (mut available, mut total, mut free) = (0u64, 0u64, 0u64);
        // SAFETY: zero-terminated path and three valid outputs.
        let ok =
            unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut available, &mut total, &mut free) };
        (ok != 0).then_some((total, available))
    })
}

pub fn statfs(path: &str) -> Option<Statfs> {
    let m = holding(if path.starts_with('/') { path } else { "/" });
    let magic = match m.kind {
        "overlay" => 0x794c_7630,
        "proc" => 0x9fa0,
        "tmpfs" => 0x0102_1994,
        "devpts" => 0x1cd1,
        "sysfs" => 0x6265_6572,
        "cgroup2" => 0x6367_7270,
        "mqueue" => 0x1980_0202,
        "ext4" => 0xef53,
        "cifs" => 0xff53_4d42,
        "nfs" | "nfs4" => 0x6969,
        _ => 0x5346_544e,
    };
    let (total, free) = match &m.space {
        Space::Empty => (0, 0),
        Space::Disk(host) => disk(host)?,
        Space::Nfs => {
            let u = crate::nfs::client::usage(&m.point)?;
            (u.total, u.avail)
        }
        // What is used is added up from the files.
        Space::Sized(size) => super::tmpfs_space(path).unwrap_or((*size, *size)),
        Space::Ram => {
            let total = physical() / 2;
            (total, total.min(memory().ullAvailPhys))
        }
    };
    Some(Statfs {
        magic,
        total,
        free,
        flags: flags(&m.options),
    })
}

/// Spaces and the like are written in octal, as the kernel does.
fn escape(s: &str) -> String {
    s.replace('\\', "\\134")
        .replace(' ', "\\040")
        .replace('\t', "\\011")
        .replace('\n', "\\012")
}

/// The text of `/proc/mounts`.
pub fn mounts_text() -> String {
    table()
        .iter()
        .map(|m| {
            format!(
                "{} {} {} {} 0 0\n",
                escape(&m.source),
                escape(&m.point),
                m.kind,
                m.options
            )
        })
        .collect()
}

/// The text of `/proc/self/mountinfo`.
pub fn mountinfo_text() -> String {
    let all = table();
    all.iter()
        .enumerate()
        .map(|(i, m)| {
            // The parent is the mount that holds the folder of the point; the root has none.
            let parent = all
                .iter()
                .enumerate()
                .filter(|(j, o)| *j != i && under(&m.point, &o.point))
                .max_by_key(|(_, o)| o.point.len())
                .map_or(0, |(j, _)| j + 1);
            let dev = if m.dev == 0 { 1 } else { m.dev };
            let ro = if m.options.starts_with("ro") {
                "ro"
            } else {
                "rw"
            };
            format!(
                "{} {parent} {}:{} / {} {} - {} {} {}\n",
                i + 1,
                dev >> 8,
                dev & 0xff,
                escape(&m.point),
                m.options,
                m.kind,
                escape(&m.source),
                ro
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn points_hold_what_is_under_them() {
        assert!(under("/data/a", "/data"));
        assert!(under("/data", "/data"));
        assert!(!under("/database", "/data"));
        assert!(under("/x", "/"));
    }

    #[test]
    fn statfs_flags_and_names() {
        assert_eq!(flags("ro,nosuid,relatime"), 0x20 | 0x1 | 0x2 | 0x1000);
        assert_eq!(escape("/my dir"), "/my\\040dir");
    }
}
