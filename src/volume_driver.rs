//! The options of the `local` volume driver (`docker volume create --opt`, `driver_opts`):
//! what a named volume is mounted from when it is not its own folder.

use crate::compose::Manifest;
use serde_json::{Map, Value};
use std::io::Write;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use windows_sys::Win32::NetworkManagement::WNet::{
    NETRESOURCEW, RESOURCETYPE_DISK, WNetAddConnection2W,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_REMOTE_PROTOCOL_INFO, FileRemoteProtocolInfo,
    GetFileInformationByHandleEx,
};

/// The options of the volumes a sandboxed loader mounts: it may not read the store's metadata.
/// Passwords stay with the parent, which opens the connections.
pub const VAR_OPTIONS: &str = "ELFO_VOLUME_OPTIONS";

/// The volume hosts that [`apply`] replaced: they are volumes all the same.
static MOVED: std::sync::OnceLock<Vec<PathBuf>> = std::sync::OnceLock::new();

/// Whether a named volume is mounted from `host`, outside the store.
pub fn moved(host: &Path) -> bool {
    MOVED.get().is_some_and(|m| m.iter().any(|p| p == host))
}

#[derive(Debug, PartialEq)]
pub enum Backing {
    /// The volume's own folder.
    Folder,
    /// `o: bind`: a folder of the host.
    Bind(PathBuf),
    /// `type: cifs`: a Windows share.
    Cifs(PathBuf),
    /// `type: tmpfs`: memory, with these mount options.
    Tmpfs(String),
    /// `type: nfs` or `nfs4`: a server's export, and `device` as written.
    Nfs(crate::nfs::host::Options, String),
}

/// The value of `name=value` in the `o` option.
fn setting<'a>(o: &'a str, name: &str) -> Option<&'a str> {
    o.split(',')
        .find_map(|x| x.split_once('=').filter(|(k, _)| *k == name).map(|x| x.1))
}

/// Refuses what the `local` driver does not know, as Docker does at creation.
pub fn check(options: &Map<String, Value>) -> Result<(), String> {
    match options
        .keys()
        .find(|k| !matches!(k.as_str(), "type" | "device" | "o" | "size"))
    {
        Some(k) => Err(format!("create volume: invalid option: \"{k}\"")),
        None => Ok(()),
    }
}

/// `//server/share/dir` as a UNC path; `addr` replaces a server name only Linux would know.
fn unc(device: &str, addr: Option<&str>) -> Result<PathBuf, String> {
    let mut parts = device.split(['/', '\\']).filter(|p| !p.is_empty());
    let (Some(server), Some(share)) = (parts.next(), parts.next()) else {
        return Err(format!(
            "cifs: device must be //server/share, got \"{device}\""
        ));
    };
    let server = addr.filter(|a| !a.is_empty()).unwrap_or(server);
    let mut path = format!(r"\\{server}\{share}");
    for p in parts {
        path.push('\\');
        path.push_str(p);
    }
    Ok(PathBuf::from(path))
}

/// What the options say to mount.
pub fn backing(options: &Map<String, Value>) -> Result<Backing, String> {
    let get = |k: &str| options.get(k).and_then(Value::as_str).unwrap_or("");
    let (kind, device, o) = (get("type"), get("device"), get("o"));
    let bind = o.split(',').any(|x| x == "bind" || x == "rbind") || kind == "none";
    if kind == "tmpfs" {
        // What is not an option of the file system is a flag of the mount.
        let kept: Vec<&str> = o
            .split(',')
            .filter(|x| {
                ["size=", "mode=", "uid=", "gid="]
                    .iter()
                    .any(|p| x.starts_with(p))
            })
            .collect();
        return Ok(Backing::Tmpfs(kept.join(",")));
    }
    if kind.is_empty() && device.is_empty() {
        return Ok(Backing::Folder);
    }
    if device.is_empty() {
        return Err("missing required option: \"device\"".to_string());
    }
    if bind {
        return Ok(Backing::Bind(PathBuf::from(device)));
    }
    match kind {
        "cifs" | "smb3" => Ok(Backing::Cifs(unc(device, setting(o, "addr"))?)),
        "nfs" | "nfs4" => Ok(Backing::Nfs(
            crate::nfs::host::options(kind, device, o)?,
            device.to_string(),
        )),
        other => Err(format!("volume type \"{other}\" is not supported")),
    }
}

/// The name of the volume `host` is the folder of (or is under), and the rest of the path.
fn named(host: &Path) -> Option<(String, PathBuf)> {
    let rest = host
        .strip_prefix(crate::store::home().join("volumes"))
        .ok()?;
    let mut parts = rest.components();
    let name = parts.next()?.as_os_str().to_str()?.to_string();
    Some((name, parts.as_path().to_path_buf()))
}

fn options_of(name: &str) -> Map<String, Value> {
    let found = if crate::sandbox::is_child() {
        std::env::var(VAR_OPTIONS)
            .ok()
            .and_then(|v| serde_json::from_str::<Value>(&v).ok())
            .map(|v| v[name].clone())
    } else {
        Some(crate::resources::volume_options(name))
    };
    found
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

/// Signs in to the share of a `cifs` volume with its `username` and `password`; without them the
/// session's own credentials serve. No drive letter is taken.
fn connect(share: &Path, o: &str) -> Result<(), String> {
    let text = share.to_string_lossy();
    let root: Vec<&str> = text.split('\\').filter(|p| !p.is_empty()).take(2).collect();
    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain([0]).collect() };
    let mut remote = wide(&format!(r"\\{}", root.join("\\")));
    let user = setting(o, "username").or_else(|| setting(o, "user"));
    let user = match (setting(o, "domain"), user) {
        (Some(d), Some(u)) => Some(wide(&format!(r"{d}\{u}"))),
        (None, Some(u)) => Some(wide(u)),
        _ if o.split(',').any(|x| x == "guest") => Some(wide("guest")),
        _ => None,
    };
    let password = setting(o, "password")
        .or_else(|| setting(o, "pass"))
        .or_else(|| o.split(',').any(|x| x == "guest").then_some(""))
        .map(wide);
    let port = match setting(o, "port") {
        None => 445,
        Some(p) => p
            .parse::<u16>()
            .map_err(|_| format!("cifs: invalid port \"{p}\""))?,
    };
    let fail = |e: String| format!("error while mounting volume: cifs {text}: {e}");
    if port != 445 {
        let user = user.as_deref().map(narrow);
        let password = password.as_deref().map(narrow);
        connect_on_port(&narrow(&remote), port, user, password).map_err(fail)?;
        return dialect(share, o).map_err(fail);
    }
    let resource = NETRESOURCEW {
        dwType: RESOURCETYPE_DISK,
        lpRemoteName: remote.as_mut_ptr(),
        // SAFETY: the other fields of the structure are not read.
        ..unsafe { std::mem::zeroed() }
    };
    let pointer = |s: &Option<Vec<u16>>| s.as_ref().map_or(std::ptr::null(), |s| s.as_ptr());
    // SAFETY: zero-terminated strings that live across the call.
    let status = unsafe { WNetAddConnection2W(&resource, pointer(&password), pointer(&user), 0) };
    if status != 0 {
        return Err(fail(
            std::io::Error::from_raw_os_error(status as i32).to_string(),
        ));
    }
    dialect(share, o).map_err(fail)
}

/// The text of a zero-terminated wide string.
fn narrow(wide: &[u16]) -> String {
    String::from_utf16_lossy(wide.strip_suffix(&[0]).unwrap_or(wide))
}

/// A server on another port: only `net use` asks Windows for one (Windows 11 24H2 and Server
/// 2025 on). The password goes through its input, not the command line.
fn connect_on_port(
    remote: &str,
    port: u16,
    user: Option<String>,
    password: Option<String>,
) -> Result<(), String> {
    let system = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    let mut net = Command::new(Path::new(&system).join("System32").join("net.exe"));
    net.arg("use").arg(remote);
    if password.is_some() {
        net.arg("*");
    }
    if let Some(u) = &user {
        net.arg(format!("/user:{u}"));
    }
    net.arg(format!("/TCPPORT:{port}")).arg("/PERSISTENT:NO");
    let mut child = net
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("port {port}: net use: {e}"))?;
    if let Some(mut input) = child.stdin.take() {
        // Ends the input, so that nothing is waited for when the server asks for more.
        let _ = writeln!(input, "{}", password.unwrap_or_default());
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("port {port}: net use: {e}"))?;
    if !out.status.success() {
        let said = String::from_utf8_lossy(&out.stderr);
        let said: Vec<&str> = said.split_whitespace().collect();
        return Err(format!("port {port}: {}", said.join(" ")));
    }
    Ok(())
}

/// Windows negotiates the newest SMB dialect both sides have; `vers` is met when that is it or
/// newer, and fails as a mount of an absent dialect does when the server's is older.
fn dialect(share: &Path, o: &str) -> Result<(), String> {
    let Some(vers) = setting(o, "vers").filter(|v| *v != "default") else {
        return Ok(());
    };
    let mut parts = vers.split('.').map(|p| p.parse::<u16>());
    let major = parts.next().and_then(Result::ok);
    let minor = parts.next().and_then(Result::ok).unwrap_or(0);
    let Some(major @ 1..=3) = major else {
        return Err(format!("unknown vers= value \"{vers}\""));
    };
    let folder = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(share)
        .map_err(|e| e.to_string())?;
    // SAFETY: a plain structure of integers, filled by the call below.
    let mut info: FILE_REMOTE_PROTOCOL_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: an open handle and a buffer of the size given.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            folder.as_raw_handle(),
            FileRemoteProtocolInfo,
            (&raw mut info).cast(),
            size_of::<FILE_REMOTE_PROTOCOL_INFO>() as u32,
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    let has = (info.ProtocolMajorVersion, info.ProtocolMinorVersion);
    if has < (major, minor) {
        return Err(format!(
            "operation not supported: vers={vers}, the server speaks SMB {}.{}",
            has.0, has.1
        ));
    }
    Ok(())
}

/// Where the host side of a volume at `host` is; `None` for a volume kept in memory. With
/// `sign_in`, shares are connected to (the parent's part).
pub fn source(host: &Path, sign_in: bool) -> Result<Option<PathBuf>, String> {
    let Some((name, rest)) = named(host) else {
        return Ok(Some(host.to_path_buf()));
    };
    let options = options_of(&name);
    let below = |p: PathBuf| {
        if rest.as_os_str().is_empty() {
            p
        } else {
            p.join(&rest)
        }
    };
    Ok(match backing(&options)? {
        Backing::Folder => Some(host.to_path_buf()),
        Backing::Bind(p) => Some(below(p)),
        Backing::Cifs(p) => {
            if sign_in {
                let o = options.get("o").and_then(Value::as_str).unwrap_or("");
                connect(&p, o)?;
            }
            Some(below(p))
        }
        Backing::Tmpfs(_) => None,
        Backing::Nfs(o, _) => {
            if sign_in {
                crate::nfs::host::mount(&name, &o)?;
            }
            None
        }
    })
}

/// Refuses a volume in memory that a running container of another version of Elfo mounts: each
/// would have its own, with nothing of the other's in it.
pub fn agrees_on_memory(m: &Manifest) -> Result<(), String> {
    for v in &m.volumes {
        let Some((name, _)) = named(Path::new(&v.host)) else {
            continue;
        };
        if !matches!(backing(&options_of(&name)), Ok(Backing::Tmpfs(_))) {
            continue;
        }
        let other = crate::resources::volume_users(&name).into_iter().find(|n| {
            crate::containers::running(n).is_some_and(|id| !crate::status::same_memory(id))
        });
        if let Some(other) = other {
            return Err(format!(
                "cannot mount volume {name}, which container {other} has in memory: {}",
                crate::status::OTHER_VERSION
            ));
        }
    }
    Ok(())
}

/// Rewrites the manifest for the loader that mounts it: a volume of a folder or a share gets
/// that path, one of memory becomes a `tmpfs` mount.
pub fn apply(m: &mut Manifest) -> Result<(), String> {
    let mut kept = Vec::new();
    let mut moved = Vec::new();
    for mut v in std::mem::take(&mut m.volumes) {
        let host = PathBuf::from(&v.host);
        match source(&host, !crate::sandbox::is_child())? {
            Some(p) => {
                if p != host {
                    v.host = p.to_string_lossy().into_owned();
                    moved.push(p);
                }
                kept.push(v);
            }
            None => {
                let name = named(&host).map(|x| x.0).unwrap_or_default();
                match backing(&options_of(&name))? {
                    Backing::Tmpfs(o) => {
                        crate::compose::tmpfs_options(&v.guest, &o, m)?;
                        m.shared_tmpfs.push((v.guest.clone(), name, v.nocopy));
                    }
                    Backing::Nfs(o, source) => m.nfs.push(crate::compose::NfsMount {
                        guest: v.guest.clone(),
                        name,
                        source,
                        address: o.address,
                        read_only: o.read_only || v.only_read,
                        nocopy: v.nocopy,
                    }),
                    _ => continue,
                }
                m.tmpfs.push(v.guest);
            }
        }
    }
    m.volumes = kept;
    let _ = MOVED.set(moved);
    Ok(())
}

/// The value of [`VAR_OPTIONS`] for the volumes of `m`, without the passwords.
pub fn for_child(m: &Manifest) -> String {
    let mut all = Map::new();
    for v in &m.volumes {
        let Some((name, _)) = named(Path::new(&v.host)) else {
            continue;
        };
        let mut options = options_of(&name);
        if let Some(o) = options.get("o").and_then(Value::as_str) {
            let public: Vec<&str> = o.split(',').filter(|x| !x.starts_with("pass")).collect();
            let public = public.join(",");
            options.insert("o".into(), Value::String(public));
        }
        if !options.is_empty() {
            all.insert(name, Value::Object(options));
        }
    }
    Value::Object(all).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(pairs: &[(&str, &str)]) -> Map<String, Value> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), Value::String((*v).to_string())))
            .collect()
    }

    #[test]
    fn local_driver_types() {
        assert_eq!(backing(&options(&[])), Ok(Backing::Folder));
        assert_eq!(
            backing(&options(&[
                ("type", "tmpfs"),
                ("device", "tmpfs"),
                ("o", "size=1m,noexec,uid=5")
            ])),
            Ok(Backing::Tmpfs("size=1m,uid=5".into()))
        );
        assert_eq!(
            backing(&options(&[
                ("type", "none"),
                ("o", "bind"),
                ("device", "D:\\x")
            ])),
            Ok(Backing::Bind("D:\\x".into()))
        );
        assert_eq!(
            backing(&options(&[
                ("type", "cifs"),
                ("device", "//nas/share/a"),
                ("o", "addr=10.0.0.2,username=u")
            ])),
            Ok(Backing::Cifs(r"\\10.0.0.2\share\a".into()))
        );
        assert!(matches!(
            backing(&options(&[
                ("type", "nfs"),
                ("device", ":/x"),
                ("o", "addr=h")
            ])),
            Ok(Backing::Nfs(..))
        ));
        assert!(backing(&options(&[("type", "nfs"), ("device", ":/x")])).is_err());
        assert!(backing(&options(&[("type", "cifs")])).is_err());
        assert!(check(&options(&[("foo", "1")])).is_err());
    }
}
