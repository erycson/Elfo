//! Docker Compose file: one service becomes the run manifest.
//!
//! Keys and formats are Compose's own, in English. A key Elfo does not handle yet is rejected
//! with an error, never silently ignored. What does not exist in Compose (marked "Elfo
//! extension"): `cache` on the volume.

use crate::yaml::{self, Value};

/// How the volume writes to the host.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Cache {
    /// Writes to the destination immediately.
    #[default]
    Direct,
    /// Write-back with this limit of pending data (Elfo extension).
    Bytes {
        bytes: u64,
        ram: bool,
        path: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct VolumeDecl {
    /// `nocopy`: an empty volume stays empty instead of getting the image's content.
    pub nocopy: bool,
    pub guest: String,
    pub host: String,
    pub only_read: bool,
    pub cache: Cache,
}

/// A volume an NFS server holds.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct NfsMount {
    pub guest: String,
    /// The volume's name, which the broker mounted it under.
    pub name: String,
    /// `device` and `addr`, for the guest's mount table.
    pub source: String,
    pub address: String,
    pub read_only: bool,
    /// Leave an empty volume empty.
    pub nocopy: bool,
}

/// `build:` of a service: the Dockerfile build the image comes from.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Build {
    /// Folder, URL or git repository (absolute once resolved).
    pub context: String,
    pub dockerfile: String,
    pub inline: String,
    /// `args`: an empty value is taken from the environment of whoever builds.
    pub args: Vec<(String, String)>,
    pub target: String,
    pub labels: Vec<(String, String)>,
    pub tags: Vec<String>,
    pub cache_from: Vec<String>,
    pub cache_to: Vec<String>,
    pub network: String,
    pub shm_size: String,
    pub extra_hosts: Vec<(String, String)>,
    /// `name=soft[:hard]`.
    pub ulimits: Vec<String>,
    pub no_cache: bool,
    pub pull: bool,
    /// `secrets`: (id, file or `env:NAME`).
    pub secrets: Vec<(String, String)>,
    pub contexts: Vec<(String, String)>,
    /// `provenance` and `sbom`, as the values of the flags (empty: not said).
    pub provenance: String,
    pub sbom: String,
    /// `ssh`: (id, agent socket; empty: the default agent).
    pub ssh: Vec<(String, String)>,
}

/// A `post_start` / `pre_stop` command, run inside the container.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Hook {
    pub command: Vec<String>,
    pub user: String,
    pub workdir: String,
    pub env: Vec<(String, String)>,
}

/// One `develop.watch` rule.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Watch {
    /// `sync`, `rebuild`, `restart`, `sync+restart` or `sync+exec`.
    pub action: String,
    pub path: String,
    pub target: String,
    pub ignore: Vec<String>,
    pub include: Vec<String>,
    pub exec: Option<Hook>,
    pub initial_sync: bool,
}

/// Run parameters of a service.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Manifest {
    /// What the CDI devices set, applied after the rest of the service was read.
    cdi_env: Vec<(String, String)>,
    /// The OCI hooks of the CDI devices, in the order of the devices.
    pub hooks: Vec<crate::oci_hooks::Hook>,
    /// The specs whose common edits were already applied.
    cdi_kinds: Vec<String>,
    /// Where the guest finds the Docker API socket (`use_api_socket`, or a volume of the
    /// host's `/var/run/docker.sock`).
    pub api_socket: Option<String>,
    /// Compose `image` (image file, relative to the Compose folder), empty if not set.
    pub image: String,
    pub entrypoint: Vec<String>,
    pub cmd: Vec<String>,
    /// Empty when Compose does not set it: the image's applies (or `/`).
    pub workdir: String,
    /// Compose `user`, empty if not set.
    pub user: String,
    pub env: Vec<(String, String)>,
    pub volumes: Vec<VolumeDecl>,
    /// Memory-only folders (`tmpfs`).
    pub tmpfs: Vec<String>,
    /// Those of them that are volumes: the mount point, the volume and `nocopy`.
    pub shared_tmpfs: Vec<(String, String, bool)>,
    /// The volumes of `type: nfs`, filled by [`crate::volume_driver::apply`].
    pub nfs: Vec<NfsMount>,
    /// Per-process committed-memory limit, in bytes.
    pub memory: Option<u64>,
    /// Maximum number of simultaneous processes.
    pub processes: Option<u32>,
    /// CPU hard cap, in 1/100 of a percent of the whole machine (`cpus`, `cpu_quota`/`cpu_period`).
    pub cpu_rate: Option<u32>,
    /// Relative CPU weight 1..=9 for the Job Object (`cpu_shares`; 1024 is Docker's default).
    pub cpu_weight: Option<u32>,
    /// Processors the container may use, as an affinity mask (`cpuset`, `cpu_count`).
    pub cpuset: Option<u64>,
    /// `cpus` / `cpu_period` / `cpu_quota` as written, to be combined after the loop.
    cpu_keys: Vec<(String, String)>,
    /// Warnings for the user (what was requested and Elfo does not apply).
    pub warnings: Vec<String>,
    /// ulimits, shm, swap, OOM, I/O and the other cgroup values (see `limits.rs`).
    pub limits: crate::limits::Limits,
    /// Published ports.
    pub ports: Vec<crate::ports::Port>,
    /// `expose` entries (`80`, `53/udp`, `8000-8005`), published by `-P`.
    pub expose: Vec<String>,
    /// `-P`: every exposed port gets a free host port.
    pub publish_all: bool,
    pub network: Network,
    /// Service `networks` names (resolved into `network` by `parse`).
    pub networks: Vec<String>,
    /// The service's `healthcheck`; it wins over the image's.
    pub health: Option<crate::health::Health>,
    /// `healthcheck: {disable: true}` or `test: [NONE]`: the image's does not apply.
    pub health_off: bool,
    /// `healthcheck` without `test` (`run --health-interval`): adjusts the image's own check.
    pub health_tune: Option<crate::health::Health>,
    pub restart: crate::health::Restart,
    pub pacing: crate::health::Pacing,
    /// `env_file` entries: (path, required). The files are read by the caller, which knows the folder.
    pub env_files: Vec<(String, bool)>,
    pub container_name: String,
    pub hostname: String,
    pub domainname: String,
    pub labels: Vec<(String, String)>,
    /// `extra_hosts`: (name, address).
    pub hosts: Vec<(String, String)>,
    pub dns: Vec<String>,
    pub dns_search: Vec<String>,
    /// `stop_signal` (number); None is SIGTERM.
    pub stop_signal: Option<u32>,
    /// `stop_grace_period` in seconds; None is 10.
    pub stop_grace: Option<u64>,
    pub init: bool,
    /// `read_only`: the root is read-only (volumes and `tmpfs` keep their own mode).
    pub read_only: bool,
    /// `tty`: the guest sees a terminal on descriptors 0, 1 and 2.
    pub tty: bool,
    /// `stdin_open`: with a terminal, what is typed here is typed on it.
    pub stdin_open: bool,
    /// `x-elfo-gui` (`--gui`): graphical programs open windows on the Windows desktop.
    pub gui: bool,
    /// The sound devices of the host were asked for (`/dev/snd`): the microphone too.
    pub sound: bool,
    /// The game controllers of the host were asked for (`/dev/input`).
    pub input: bool,
    /// The graphics card was asked for (`--gpus`, `/dev/dri`).
    pub gpu: bool,
    /// Where the guest finds a PulseAudio socket of the host that was mounted.
    pub sound_sockets: Vec<String>,
    pub build: Option<Build>,
    pub profiles: Vec<String>,
    /// `scale` or `deploy.replicas` (None: one).
    pub replicas: Option<u32>,
    /// `links` and `external_links`: (container or service, alias).
    pub links: Vec<(String, String)>,
    /// `volumes_from`: (service or `container:name`, read-only).
    pub volumes_from: Vec<(String, bool)>,
    pub post_start: Vec<Hook>,
    pub pre_stop: Vec<Hook>,
    pub watch: Vec<Watch>,
    pub dns_opt: Vec<String>,
    /// `network_mode: service:x` or `container:x`: the name it shares the network with.
    pub share_network: String,
    /// `x-elfo-netns-ports`: what the container whose network this one joined publishes.
    pub netns_ports: String,
    /// `logging.driver` (empty: the default).
    pub logging: String,
    /// `max-size` and `max-file` of the log (size 0: never rotated).
    pub log_size: u64,
    pub log_files: u32,
    /// `logging.options`, for the drivers that send the log elsewhere.
    pub log_opts: Vec<(String, String)>,
    pub pull_policy: String,
    /// `depends_on`: (service, condition, required).
    pub depends_on: Vec<(String, Condition, bool)>,
    /// Network aliases of the service (all its networks).
    pub aliases: Vec<String>,
    /// Project name and the service's position in it, from 1 (0: not part of a project).
    pub project: String,
    pub service_index: u32,
    /// Fixed addresses (`ipv4_address`, `ipv6_address`, `link_local_ips`) and `mac_address`.
    /// `attach: false`: `up` does not follow its logs.
    pub no_attach: bool,
    pub ipv4: String,
    /// `interface_name` of the service's network: what `eth0` is called.
    pub interface: String,
    pub ipv6: String,
    pub link_local: Vec<String>,
    pub mac: String,
}

/// What `depends_on` waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Condition {
    /// The dependency has started.
    Started,
    /// The dependency's healthcheck passes.
    Healthy,
    /// The dependency ran and exited with 0.
    Completed,
}

/// One service of a project: its name and manifest.
#[derive(Debug, Clone)]
pub struct Service {
    pub name: String,
    pub manifest: Manifest,
}

/// A Compose file: the project and its services, in file order.
#[derive(Debug, Clone)]
pub struct Project {
    pub services: Vec<Service>,
}

/// What the container sees of the network (AppContainer: network capabilities).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Network {
    /// Outbound to the internet and the local network, plus servers; guest ports translated.
    #[default]
    Bridge,
    /// `network_mode: none`: only what is internal to the container.
    None,
    /// Only `internal: true` networks: no internet, only the private network.
    Internal,
    /// `network_mode: host`: guest ports are the host's.
    Host,
}

impl Manifest {
    /// What the container may do with the sound of Windows: nothing without `--gui` or a
    /// sound device.
    pub fn audio_access(&self) -> Option<crate::audio::Access> {
        if self.sound || !self.sound_sockets.is_empty() {
            Some(crate::audio::Access::Record)
        } else {
            self.gui.then_some(crate::audio::Access::Play)
        }
    }

    /// What to run: `entrypoint` followed by the given arguments, or by `command` if there are none.
    pub fn argv(&self, extra: &[String]) -> Vec<String> {
        let mut v = self.entrypoint.clone();
        v.extend(if extra.is_empty() {
            self.cmd.clone()
        } else {
            extra.to_vec()
        });
        v
    }
}

/// Splits like the shell: spaces separate; single or double quotes group. The backslash is
/// literal (Windows paths).
fn words(s: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut has = false;
    let mut quotes: Option<char> = None;
    for c in s.chars() {
        match (quotes, c) {
            (Some(q), c) if c == q => quotes = None,
            (Some(_), c) => current.push(c),
            (None, '"' | '\'') => {
                quotes = Some(c);
                has = true;
            }
            (None, c) if c.is_whitespace() => {
                if has {
                    out.push(std::mem::take(&mut current));
                    has = false;
                }
            }
            (None, c) => {
                current.push(c);
                has = true;
            }
        }
    }
    if quotes.is_some() {
        return Err("unclosed quotes".to_string());
    }
    if has {
        out.push(current);
    }
    Ok(out)
}

/// Size in Compose format: `b`, `k`/`kb`, `m`/`mb`, `g`/`gb` (no suffix, bytes).
pub fn size(s: &str) -> Result<u64, String> {
    let t = s.trim().to_ascii_lowercase();
    let end = t.find(|c: char| !c.is_ascii_digit()).unwrap_or(t.len());
    let mult = match &t[end..] {
        "" | "b" => 1u64,
        "k" | "kb" => 1 << 10,
        "m" | "mb" => 1 << 20,
        "g" | "gb" => 1 << 30,
        _ => return Err(format!("invalid size: {s}")),
    };
    t[..end]
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(mult))
        .filter(|&n| n > 0)
        .ok_or_else(|| format!("invalid size: {s}"))
}

fn boolean(s: &str) -> Result<bool, String> {
    match s.to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" => Ok(true),
        "false" | "no" | "off" => Ok(false),
        _ => Err(format!("expected true or false, got {s}")),
    }
}

fn scalar<'a>(v: &'a Value, location: &str) -> Result<&'a str, String> {
    v.text()
        .ok_or_else(|| format!("{location}: expected a simple value"))
}

/// `command` and `entrypoint`: text (split like the shell) or a list.
fn command(v: &Value, location: &str) -> Result<Vec<String>, String> {
    match v {
        Value::Scalar(s) => words(s).map_err(|e| format!("{location}: {e}")),
        Value::List(l) => l
            .iter()
            .map(|x| scalar(x, location).map(str::to_string))
            .collect(),
        Value::Map(_) => Err(format!("{location}: expected text or a list")),
    }
}

fn environment(v: &Value, env: &mut Vec<(String, String)>) -> Result<(), String> {
    let mut put = |k: &str, val: Option<String>| {
        // Without a value, inherit from the host environment (like Compose); if it is not there either, leave it unset.
        if let Some(val) = val.or_else(|| std::env::var(k).ok()) {
            env.retain(|(x, _)| x != k);
            env.push((k.to_string(), val));
        }
    };
    match v {
        Value::Map(m) => {
            for (k, val) in m {
                let t = scalar(val, &format!("environment.{k}"))?;
                put(k, (!t.is_empty()).then(|| t.to_string()));
            }
        }
        Value::List(l) => {
            for x in l {
                let t = scalar(x, "environment")?;
                match t.split_once('=') {
                    Some((k, val)) if !k.is_empty() => put(k, Some(val.to_string())),
                    None if !t.is_empty() => put(t, None),
                    _ => return Err(format!("environment: invalid item: {t}")),
                }
            }
        }
        Value::Scalar(_) => return Err("environment: expected a map or a list".to_string()),
    }
    Ok(())
}

pub fn is_host_path(s: &str) -> bool {
    let b = s.as_bytes();
    s.starts_with(['/', '.', '~', '\\'])
        || s.contains(['/', '\\'])
        || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
}

/// Short form: `origin:destination[:mode]`; the origin may have a drive letter (`D:\data`).
fn volume_short(s: &str) -> Result<VolumeDecl, String> {
    let mut parts: Vec<String> = Vec::new();
    for p in s.split(':') {
        let single = parts.len() == 1;
        match parts.last_mut() {
            // `D` followed by `\data` or `/data`: the drive letter goes back into the path.
            Some(prev)
                if single
                    && prev.len() == 1
                    && prev.as_bytes()[0].is_ascii_alphabetic()
                    && p.starts_with(['\\', '/']) =>
            {
                prev.push(':');
                prev.push_str(p);
            }
            _ => parts.push(p.to_string()),
        }
    }
    if let [d] = parts.as_slice()
        && d.starts_with('/')
    {
        return Ok(VolumeDecl {
            guest: d.clone(),
            host: crate::store::anonymous(d)?.to_string_lossy().into_owned(),
            only_read: false,
            nocopy: false,
            cache: Cache::Direct,
        });
    }
    let (origin, destination, mode) = match parts.as_slice() {
        [o, d] => (o, d, ""),
        [o, d, m] => (o, d, m.as_str()),
        _ => return Err(format!("volumes: invalid format: {s}")),
    };
    // Without a slash or drive, the origin is the name of a volume managed by Elfo.
    let origin = if is_host_path(origin) {
        origin.clone()
    } else {
        crate::store::volume(origin)?.to_string_lossy().into_owned()
    };
    if !destination.starts_with('/') {
        return Err(format!("volumes: {s}: the destination must be absolute"));
    }
    let (mut ro, mut nocopy) = (false, false);
    for m in mode.split(',').filter(|m| !m.is_empty()) {
        match m {
            "ro" => ro = true,
            "rw" => ro = false,
            "nocopy" => nocopy = true,
            other => return Err(format!("volumes: {s}: unsupported mode: {other}")),
        }
    }
    Ok(VolumeDecl {
        guest: destination.clone(),
        host: origin,
        only_read: ro,
        nocopy,
        cache: Cache::Direct,
    })
}

/// Volume `cache` (Elfo extension): `direct`, a size, or `{size, storage, path}`.
fn cache(v: &Value) -> Result<Cache, String> {
    match v {
        Value::Scalar(s) if s == "direct" => Ok(Cache::Direct),
        Value::Scalar(s) => Ok(Cache::Bytes {
            bytes: size(s).map_err(|e| format!("cache: {e}"))?,
            ram: false,
            path: None,
        }),
        Value::Map(m) => {
            let (mut bytes, mut ram, mut path) = (None, false, None);
            for (k, val) in m {
                let t = scalar(val, &format!("cache.{k}"))?;
                match k.as_str() {
                    "size" => bytes = Some(size(t).map_err(|e| format!("cache: {e}"))?),
                    "storage" => {
                        ram = match t {
                            "ram" => true,
                            "file" => false,
                            _ => return Err(format!("cache.storage: use file or ram, got {t}")),
                        }
                    }
                    "path" => path = Some(t.to_string()),
                    _ => return Err(format!("cache: unknown key: {k}")),
                }
            }
            let bytes = bytes.ok_or("cache: missing size")?;
            Ok(Cache::Bytes { bytes, ram, path })
        }
        Value::List(_) => Err("cache: expected text or a map".to_string()),
    }
}

/// Long form of a volume.
fn volume_long(m: &[(String, Value)], m_out: &mut Manifest) -> Result<(), String> {
    let (mut kind, mut origin, mut destination, mut ro, mut c) =
        ("volume".to_string(), None, None, false, Cache::Direct);
    let (mut create_host, mut subpath) = (true, String::new());
    let mut nocopy = false;
    let mut tmpfs_extra: Vec<String> = Vec::new();
    for (k, v) in m {
        match k.as_str() {
            "type" => kind = scalar(v, "volumes.type")?.to_string(),
            "source" => origin = Some(scalar(v, "volumes.source")?.to_string()),
            "target" => destination = Some(scalar(v, "volumes.target")?.to_string()),
            "read_only" => ro = boolean(scalar(v, "volumes.read_only")?)?,
            "cache" => c = cache(v)?,
            "bind" => {
                for (key, x) in v.map().ok_or("volumes.bind: expected a map")? {
                    match key.as_str() {
                        "create_host_path" => {
                            create_host = boolean(scalar(x, "volumes.bind.create_host_path")?)?;
                        }
                        // As Docker on a host without SELinux and without mounts under the
                        // source: accepted, with nothing to change.
                        "propagation" | "selinux" | "recursive" => {}
                        other => return Err(format!("volumes.bind: unsupported key: {other}")),
                    }
                }
            }
            "volume" => {
                for (key, x) in v.map().ok_or("volumes.volume: expected a map")? {
                    match key.as_str() {
                        "nocopy" => nocopy = boolean(scalar(x, "volumes.volume.nocopy")?)?,
                        "labels" => {}
                        "subpath" => subpath = scalar(x, "volumes.volume.subpath")?.to_string(),
                        other => return Err(format!("volumes.volume: unsupported key: {other}")),
                    }
                }
            }
            "tmpfs" => {
                for (key, x) in v.map().ok_or("volumes.tmpfs: expected a map")? {
                    let text = scalar(x, "volumes.tmpfs")?;
                    match key.as_str() {
                        "size" => tmpfs_extra.push(format!("size={text}")),
                        // YAML writes it `0o1770` or `01770` (octal) or as a plain number.
                        "mode" => {
                            let octal = text.strip_prefix("0o").or_else(|| text.strip_prefix('0'));
                            let n = match octal {
                                Some(o) => u32::from_str_radix(o, 8),
                                None => text.parse(),
                            }
                            .map_err(|_| format!("volumes.tmpfs.mode: invalid: {text}"))?;
                            tmpfs_extra.push(format!("mode={n:o}"));
                        }
                        other => return Err(format!("volumes.tmpfs: unsupported key: {other}")),
                    }
                }
            }
            "consistency" => {}
            other => return Err(format!("volumes: unsupported key: {other}")),
        }
    }
    let destination = destination.ok_or("volumes: missing target")?;
    if !destination.starts_with('/') {
        return Err(format!("volumes: target {destination}: must be absolute"));
    }
    match kind.as_str() {
        "bind" => {
            let host = origin.ok_or("volumes: bind without source")?;
            if !create_host && !std::path::Path::new(&host).exists() {
                return Err(format!(
                    "volumes: bind source {host} does not exist (create_host_path is false)"
                ));
            }
            m_out.volumes.push(VolumeDecl {
                guest: destination,
                host,
                only_read: ro,
                nocopy,
                cache: c,
            });
        }
        "tmpfs" => {
            tmpfs_options(&destination, &tmpfs_extra.join(","), m_out)?;
            m_out.tmpfs.push(destination);
        }
        "volume" => {
            let name = origin.ok_or("volumes: volume without source")?;
            let mut host = crate::store::volume(&name)?;
            if !subpath.is_empty() {
                host = host.join(subpath.trim_matches('/'));
            }
            m_out.volumes.push(VolumeDecl {
                guest: destination,
                host: host.to_string_lossy().into_owned(),
                only_read: ro,
                nocopy,
                cache: c,
            });
        }
        other => return Err(format!("volumes: unsupported type: {other}")),
    }
    Ok(())
}

/// `ports`: (host, guest). Without a published port Docker picks one at random; here the guest
/// port already becomes a free host port (see `ports.rs`), so there is nothing to register.
/// Accepts ranges (`8000-8002:80-82`), a host address (`127.0.0.1:8080:80`) and a protocol
/// (`53:53/udp`; the translation of the guest's port does not depend on it).
fn port(v: &Value, output: &mut Vec<crate::ports::Port>) -> Result<(), String> {
    let mut ip = String::new();
    let mut proto = "tcp".to_string();
    let (published, target) = match v {
        Value::Scalar(s) => {
            let (spec, p) = s.split_once('/').unwrap_or((s, "tcp"));
            proto = p.to_string();
            // A host address in front: `ip:host:guest`, `[::1]:host:guest`, `ip::guest`.
            let rest = if let Some(r) = spec.strip_prefix('[') {
                let (a, r) = r
                    .split_once("]:")
                    .ok_or_else(|| format!("ports: invalid format: {s}"))?;
                ip = a.to_string();
                r
            } else if spec.matches(':').count() == 2 {
                let (a, r) = spec.split_once(':').unwrap_or(("", spec));
                ip = a.to_string();
                r
            } else {
                spec
            };
            match rest.split(':').collect::<Vec<_>>().as_slice() {
                [t] => (None, (*t).to_string()),
                [p, t] => ((!p.is_empty()).then(|| (*p).to_string()), (*t).to_string()),
                _ => return Err(format!("ports: invalid format: {s}")),
            }
        }
        Value::Map(m) => {
            let mut target = None;
            let mut published = None;
            for (k, val) in m {
                match k.as_str() {
                    "target" => target = Some(scalar(val, "ports.target")?.to_string()),
                    "published" => published = Some(scalar(val, "ports.published")?.to_string()),
                    "protocol" => proto = scalar(val, "ports.protocol")?.to_string(),
                    "host_ip" => ip = scalar(val, "ports.host_ip")?.to_string(),
                    "mode" | "name" | "app_protocol" => {}
                    other => return Err(format!("ports: unsupported key: {other}")),
                }
            }
            (published, target.ok_or("ports: missing target")?)
        }
        Value::List(_) => return Err("ports: invalid item".to_string()),
    };
    if !matches!(proto.as_str(), "tcp" | "udp" | "sctp") {
        return Err(format!("ports: invalid protocol: {proto}"));
    }
    if !ip.is_empty() && ip.parse::<std::net::IpAddr>().is_err() {
        return Err(format!("ports: invalid IP address: {ip}"));
    }
    let (udp, sctp) = (proto == "udp", proto == "sctp");
    let mk = |host: u16, guest: u16| crate::ports::Port {
        host,
        guest,
        udp,
        sctp,
        ip: ip.clone(),
    };
    let numbers = |t: &str| -> Result<Vec<u16>, String> {
        let one = |x: &str| {
            x.parse::<u16>()
                .ok()
                .filter(|&n| n != 0)
                .ok_or_else(|| format!("ports: invalid port: {t}"))
        };
        match t.split_once('-') {
            Some((a, z)) => {
                let (a, z) = (one(a)?, one(z)?);
                if a > z {
                    return Err(format!("ports: invalid range: {t}"));
                }
                Ok((a..=z).collect())
            }
            None => Ok(vec![one(t)?]),
        }
    };
    let guest = numbers(&target)?;
    if let Some(p) = published.filter(|p| !p.is_empty()) {
        let host = numbers(&p)?;
        match (host.len(), guest.len()) {
            (h, g) if h == g => output.extend(host.into_iter().zip(guest).map(|(h, g)| mk(h, g))),
            // A range of host ports for one container port: the first one is used.
            (_, 1) => output.push(mk(host[0], guest[0])),
            _ => {
                return Err(format!(
                    "ports: the ranges {p} and {target} must have the same length"
                ));
            }
        }
    } else {
        // No host port: a free one is picked when the container starts.
        output.extend(guest.into_iter().map(|g| mk(0, g)));
    }
    Ok(())
}

/// The service's `networks`: a list of names or a name -> options map. Returns the names and
/// every alias given.
fn networks_of(
    v: &Value,
    fixed: &mut [String; 4],
    link_local: &mut Vec<String>,
) -> Result<(Vec<String>, Vec<String>), String> {
    match v {
        Value::List(l) => Ok((
            l.iter()
                .map(|x| scalar(x, "networks").map(str::to_string))
                .collect::<Result<_, _>>()?,
            Vec::new(),
        )),
        Value::Map(m) => {
            let mut aliases = Vec::new();
            for (k, o) in m {
                let Some(o) = o.map() else { continue };
                for (key, x) in o {
                    match key.as_str() {
                        "aliases" => aliases.extend(strings_of(x, "networks.aliases")?),
                        "ipv4_address" => fixed[0] = scalar(x, key)?.to_string(),
                        "ipv6_address" => fixed[1] = scalar(x, key)?.to_string(),
                        "mac_address" => fixed[2] = scalar(x, key)?.to_string(),
                        "link_local_ips" => link_local.extend(strings_of(x, key)?),
                        // `driver_opts` of an endpoint are applied by the project.
                        "use_service_name_alias" | "priority" | "gw_priority" | "driver_opts" => {}
                        "interface_name" => fixed[3] = scalar(x, key)?.to_string(),
                        other => {
                            return Err(format!("networks.{k}: unsupported key: {other}"));
                        }
                    }
                }
            }
            Ok((m.iter().map(|(k, _)| k.clone()).collect(), aliases))
        }
        Value::Scalar(_) => Err("networks: expected a list or a map".to_string()),
    }
}

/// `depends_on`: a list of names, or a map name -> `{condition, required, restart}`.
fn depends_of(v: &Value) -> Result<Vec<(String, Condition, bool)>, String> {
    match v {
        Value::List(l) => l
            .iter()
            .map(|x| {
                Ok((
                    scalar(x, "depends_on")?.to_string(),
                    Condition::Started,
                    true,
                ))
            })
            .collect(),
        Value::Map(m) => m
            .iter()
            .map(|(name, o)| {
                let (mut condition, mut required) = (Condition::Started, true);
                for (k, x) in o.map().ok_or("depends_on: expected a map per service")? {
                    match k.as_str() {
                        "condition" => {
                            condition = match scalar(x, "depends_on.condition")? {
                                "service_started" => Condition::Started,
                                "service_healthy" => Condition::Healthy,
                                "service_completed_successfully" => Condition::Completed,
                                other => {
                                    return Err(format!("depends_on: unknown condition: {other}"));
                                }
                            }
                        }
                        "required" => required = boolean(scalar(x, "depends_on.required")?)?,
                        "restart" => {}
                        other => return Err(format!("depends_on: unsupported key: {other}")),
                    }
                }
                Ok((name.clone(), condition, required))
            })
            .collect(),
        Value::Scalar(_) => Err("depends_on: expected a list or a map".to_string()),
    }
}

/// `logging.driver` and `logging.options`, with the daemon's messages.
fn log_options(r: &mut Manifest, options: &[(String, String)]) -> Result<(), String> {
    let driver = r.logging.clone();
    r.log_opts = options.to_vec();
    match driver.as_str() {
        "" | "json-file" | "local" => {}
        "none" if options.is_empty() => return Ok(()),
        "none" => return Err("invalid logging opts for driver none".to_string()),
        d if crate::logdriver::REMOTE.contains(&d) => return remote_log_options(r, d, options),
        // What a Linux daemon without systemd's journal or Google's credentials answers.
        "journald" => return Err("journald is not enabled on this host".to_string()),
        "gcplogs" => {
            return Err(
                "unable to connect or authenticate with Google Cloud Logging: \
                        google: could not find default credentials"
                    .to_string(),
            );
        }
        d => {
            return Err(format!(
                "error looking up logging plugin {d}: plugin \"{d}\" not found"
            ));
        }
    }
    let local = driver == "local";
    (r.log_size, r.log_files) = if local { (20_000_000, 5) } else { (0, 1) };
    for (k, v) in options {
        match k.as_str() {
            "max-size" => r.log_size = size(v).map_err(|_| format!("invalid size: '{v}'"))?,
            "max-file" => {
                r.log_files = v
                    .parse()
                    .ok()
                    .filter(|&n| n >= 1)
                    .ok_or("max-file cannot be less than 1")?;
            }
            "compress" | "mode" | "max-buffer-size" => {}
            "labels" | "labels-regex" | "env" | "env-regex" | "tag" if !local => {}
            other => {
                return Err(format!(
                    "unknown log opt '{other}' for {} log driver",
                    if local { "local" } else { "json-file" }
                ));
            }
        }
    }
    Ok(())
}

/// A driver that sends the log elsewhere keeps a local copy for `logs`: `cache-max-size` and
/// `cache-max-file` bound it, and `cache-disabled` removes it.
fn remote_log_options(
    r: &mut Manifest,
    driver: &str,
    options: &[(String, String)],
) -> Result<(), String> {
    crate::logdriver::validate(driver, options)?;
    (r.log_size, r.log_files) = (20_000_000, 5);
    for (k, v) in options {
        match k.as_str() {
            "cache-max-size" => {
                r.log_size = size(v).map_err(|_| format!("invalid size: '{v}'"))?;
            }
            "cache-max-file" => {
                r.log_files = v
                    .parse()
                    .ok()
                    .filter(|&n| n >= 1)
                    .ok_or("cache-max-file cannot be less than 1")?;
            }
            _ => {}
        }
    }
    Ok(())
}

/// The service's `healthcheck`.
fn health_of(v: &Value, r: &mut Manifest) -> Result<(), String> {
    use crate::health::{Health, duration};
    let m = v.map().ok_or("healthcheck: expected a map")?;
    let mut s = Health::new(Vec::new());
    let mut test = None;
    for (k, val) in m {
        let t = |location: &str| scalar(val, location).map(str::to_string);
        match k.as_str() {
            "test" => {
                let list = match val {
                    Value::Scalar(t) => vec!["CMD-SHELL".to_string(), t.clone()],
                    Value::List(l) => l
                        .iter()
                        .map(|x| scalar(x, "healthcheck.test").map(str::to_string))
                        .collect::<Result<_, _>>()?,
                    Value::Map(_) => return Err("invalid healthcheck.test".to_string()),
                };
                test = Some(Health::test_of(&list)?);
            }
            "interval" => {
                s.interval = duration(&t("healthcheck.interval")?)?;
            }
            "timeout" => {
                s.time = duration(&t("healthcheck.timeout")?)?;
            }
            "start_period" => {
                s.start = duration(&t("healthcheck.start_period")?)?;
            }
            "start_interval" => {
                s.start_interval = duration(&t("healthcheck.start_interval")?)?;
            }
            "retries" => {
                s.attempts = t("healthcheck.retries")?
                    .parse()
                    .map_err(|_| "invalid healthcheck.retries".to_string())?;
            }
            "disable" => r.health_off = t("healthcheck.disable")? == "true",
            other => return Err(format!("healthcheck: unsupported key: {other}")),
        }
    }
    match test {
        Some(None) => r.health_off = true,
        Some(Some(t)) if !r.health_off => {
            s.test = t;
            r.health = Some(s);
        }
        // Without `test`: only timings, applied over the image's check (`docker run --health-interval`).
        None if !r.health_off && s != Health::new(Vec::new()) => {
            r.health_tune = Some(s);
        }
        None if !r.health_off => return Err("healthcheck: missing test".to_string()),
        _ => {}
    }
    Ok(())
}

/// The mount options of a `tmpfs`: `size`, `mode`, `uid` and `gid` are applied (to the limits
/// table, which goes to the container); the other flags of the kernel change nothing here.
pub(crate) fn tmpfs_options(path: &str, options: &str, out: &mut Manifest) -> Result<(), String> {
    let path = path.trim_end_matches('/');
    let (mut mode, mut uid, mut gid) = (0o1777u32, 0u32, 0u32);
    for option in options.split(',').filter(|o| !o.is_empty()) {
        let (k, v) = option.split_once('=').unwrap_or((option, ""));
        let bad = || format!("tmpfs {path}: invalid option: {option}");
        match k {
            "size" => {
                let n = size(v).map_err(|_| bad())?;
                out.limits.set(&format!("tmpfs:{path}"), n);
            }
            "mode" => mode = u32::from_str_radix(v, 8).map_err(|_| bad())?,
            "uid" => uid = v.parse().map_err(|_| bad())?,
            "gid" => gid = v.parse().map_err(|_| bad())?,
            "rw" | "noexec" | "nosuid" | "nodev" | "exec" | "suid" | "dev" | "relatime"
            | "noatime" | "strictatime" | "sync" | "async" => {}
            _ => return Err(bad()),
        }
    }
    out.limits
        .set(&format!("tmpfsown:{path}"), format!("{mode} {uid} {gid}"));
    Ok(())
}

fn tmpfs_of(v: &Value, out: &mut Manifest) -> Result<(), String> {
    let items: Vec<&Value> = match v {
        Value::List(l) => l.iter().collect(),
        Value::Scalar(_) => vec![v],
        Value::Map(_) => return Err("tmpfs: expected text or a list".to_string()),
    };
    for i in items {
        let t = scalar(i, "tmpfs")?;
        let (path, options) = t.split_once(':').unwrap_or((t, ""));
        if !path.starts_with('/') {
            return Err(format!("tmpfs {t}: must be absolute"));
        }
        tmpfs_options(path, options, out)?;
        out.tmpfs.push(path.to_string());
    }
    Ok(())
}

/// Whether a volume source names the socket of the Docker daemon, however Windows wrote it.
fn is_api_socket(source: &str) -> bool {
    let s = source.replace('\\', "/");
    let s = match s.as_bytes() {
        [_, b':', ..] => &s[2..],
        _ => &s,
    };
    matches!(
        s.trim_start_matches('/'),
        "var/run/docker.sock" | "run/docker.sock" | "./pipe/docker_engine" | "./pipe/elfo_engine"
    )
}

/// A volume that shares the PulseAudio socket of a Linux host, or its folder: where the guest
/// finds the socket. Elfo serves the sound itself.
fn pulse_socket(source: &str, guest: &str) -> Option<String> {
    let runtime = ["/run/", "/var/run/", "/tmp/"];
    // `/pulse/native` alone is `$XDG_RUNTIME_DIR/pulse/native` with the variable not set.
    if !runtime.iter().any(|p| source.starts_with(p)) && !source.starts_with("/pulse") {
        return None;
    }
    let source = source.trim_end_matches('/');
    if source.ends_with("/pulse") {
        return Some(format!("{}/native", guest.trim_end_matches('/')));
    }
    [
        "/pulse/native",
        "/pulseaudio.socket",
        "/pulse-socket",
        "/pulse.socket",
    ]
    .iter()
    .any(|end| source.ends_with(end))
    .then(|| guest.to_string())
}

/// A CDI device: what its spec lists is added to the service. A GPU no spec names is the
/// one `--gpus` gives.
fn cdi_device(name: &str, r: &mut Manifest) -> Result<(), String> {
    let found = crate::cdi::matching(crate::cdi::devices(), name);
    if found.is_empty() {
        if name.starts_with("nvidia.com/gpu") && crate::gpu::available() {
            r.gpu = true;
            return Ok(());
        }
        return Err(format!(
            "CDI device injection failed: unresolvable CDI devices {name}"
        ));
    }
    let mut all = Vec::new();
    for device in found {
        let kind = device.name.split_once('=').map_or("", |(k, _)| k);
        let mut edits = device.edits;
        // The hooks of the whole spec run once, however many of its devices are asked for.
        if r.cdi_kinds.iter().any(|k| k == kind) {
            if let Some(common) = edits.first_mut() {
                common.hooks.clear();
            }
        } else {
            r.cdi_kinds.push(kind.to_string());
        }
        all.extend(edits);
    }
    for edits in all {
        r.hooks.extend(edits.hooks);
        r.cdi_env.extend(edits.env);
        for (host, container, read_only) in edits.mounts {
            let mode = if read_only { ":ro" } else { "" };
            let volume = volume_short(&format!("{host}:{container}{mode}"))?;
            if !r.volumes.contains(&volume) {
                r.volumes.push(volume);
            }
        }
        for node in edits.devices {
            device_of(&node, r)?;
        }
        for group in edits.groups {
            r.limits.add("group_add", group);
        }
    }
    Ok(())
}

/// A device of `devices`/`--device`: `host[:container[:rwm]]`. A host device that guests know is
/// already in /dev; a Windows file or folder is mounted at the container path; anything else is
/// the daemon's error.
fn device_of(spec: &str, r: &mut Manifest) -> Result<(), String> {
    const KNOWN: [&str; 8] = [
        "null", "zero", "full", "random", "urandom", "tty", "console", "ptmx",
    ];
    let missing = |p: &str| {
        format!(
            "error gathering device information while adding custom device \"{p}\": no such file or directory"
        )
    };
    if crate::cdi::is_name(spec) {
        r.limits.add("cdi_devices", spec);
        return cdi_device(spec, r);
    }
    let mut parts: Vec<String> = Vec::new();
    for p in spec.split(':') {
        let single = parts.len() == 1;
        match parts.last_mut() {
            Some(prev)
                if single
                    && prev.len() == 1
                    && prev.as_bytes()[0].is_ascii_alphabetic()
                    && p.starts_with(['\\', '/']) =>
            {
                prev.push(':');
                prev.push_str(p);
            }
            _ => parts.push(p.to_string()),
        }
    }
    let host = parts.first().cloned().unwrap_or_default();
    let modes = parts
        .last()
        .filter(|m| parts.len() > 1 && m.chars().all(|c| "rwm".contains(c)));
    if let Some(m) = parts.get(2).or(modes.filter(|_| parts.len() == 2))
        && !m.chars().all(|c| "rwm".contains(c))
    {
        return Err(format!("invalid device mode: {m}"));
    }
    // What `inspect` answers in `HostConfig.Devices`.
    let perms = parts.get(2).or(modes.filter(|_| parts.len() == 2));
    let inside = parts.get(1).filter(|c| c.starts_with('/')).unwrap_or(&host);
    let perms = perms.map_or("rwm", String::as_str);
    r.limits
        .add("host_devices", format!("{host}|{inside}|{perms}"));
    if host == "/dev/snd" || host.starts_with("/dev/snd/") {
        r.sound = true;
        return Ok(());
    }
    if host == "/dev/input" || host.starts_with("/dev/input/") {
        r.input = true;
        return Ok(());
    }
    if host == "/dev/dri" || host.starts_with("/dev/dri/") {
        if !crate::gpu::available() {
            return Err(missing(&host));
        }
        r.gpu = true;
        return Ok(());
    }
    if let Some(name) = host.strip_prefix("/dev/") {
        return if KNOWN.contains(&name) {
            Ok(())
        } else {
            Err(missing(&host))
        };
    }
    if !std::path::Path::new(&host).exists() {
        return Err(missing(&host));
    }
    let container = match parts.get(1) {
        Some(c) if c.starts_with('/') => c.clone(),
        _ => format!(
            "/dev/{}",
            host.rsplit(['/', '\\']).next().unwrap_or("device")
        ),
    };
    r.volumes
        .push(volume_short(&format!("{host}:{container}"))?);
    r.limits.add("devices", spec);
    Ok(())
}

/// `gpus`: the card of the host, whichever it is, is given by the default driver and by `nvidia`.
/// Another driver, or a host with no Vulkan, is refused as Docker refuses it.
fn gpus_of(v: &Value) -> Result<bool, String> {
    let mut driver = String::new();
    let mut caps = "gpu".to_string();
    // The command line gives its `--gpus` values as a list of strings.
    let request = match v {
        Value::List(l) if matches!(l.first(), Some(Value::Scalar(_))) => &l[0],
        v => v,
    };
    match request {
        Value::Scalar(t) => {
            for part in t.split(',') {
                if let Some(d) = part.strip_prefix("driver=") {
                    driver = d.to_string();
                }
                if let Some(c) = part.strip_prefix("capabilities=") {
                    caps = format!("gpu {}", c.replace(['"', '\''], "").replace(';', " "));
                }
            }
        }
        Value::List(l) => {
            if let Some(m) = l.first().and_then(Value::map) {
                for (k, x) in m {
                    match (k.as_str(), x) {
                        ("driver", Value::Scalar(d)) => driver = d.clone(),
                        ("capabilities", Value::List(c)) => {
                            let names: Vec<&str> = c.iter().filter_map(Value::text).collect();
                            if !names.is_empty() {
                                caps = names.join(" ");
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        Value::Map(_) => {}
    }
    if matches!(driver.as_str(), "" | "nvidia") && crate::gpu::available() {
        return Ok(true);
    }
    Err(format!(
        "could not select device driver \"{driver}\" with capabilities: [[{caps}]]"
    ))
}

/// `device_cgroup_rules`: `a|b|c  major:minor  rwm`.
fn check_device_rule(rule: &str) -> Result<(), String> {
    let bad = || format!("invalid device cgroup rule format: '{rule}'");
    let f: Vec<&str> = rule.split_whitespace().collect();
    let [kind, nums, modes] = f.as_slice() else {
        return Err(bad());
    };
    let number = |n: &str| n == "*" || n.parse::<u32>().is_ok();
    let (major, minor) = nums.split_once(':').ok_or_else(bad)?;
    if !matches!(*kind, "a" | "b" | "c")
        || !number(major)
        || !number(minor)
        || modes.is_empty()
        || modes.len() > 3
        || !modes.chars().all(|c| "rwm".contains(c))
    {
        return Err(bad());
    }
    Ok(())
}

/// `ulimits`: `name: N` or `name: {soft, hard}`.
fn ulimits_of(v: &Value, r: &mut Manifest) -> Result<(), String> {
    for (name, x) in v.map().ok_or("ulimits: expected a map")? {
        let spec = match x {
            Value::Scalar(t) => t.clone(),
            Value::Map(m) => {
                let get = |k: &str| {
                    m.iter()
                        .find(|(n, _)| n == k)
                        .and_then(|(_, v)| v.text())
                        .map(str::to_string)
                };
                let soft = get("soft").ok_or("ulimits: `soft` is missing")?;
                let hard = get("hard").ok_or("ulimits: `hard` is missing")?;
                format!("{soft}:{hard}")
            }
            Value::List(_) => return Err("ulimits: invalid value".into()),
        };
        crate::limits::parse_ulimit(name, &spec)?;
        r.limits.add("ulimits", format!("{name}={spec}"));
    }
    Ok(())
}

/// `blkio_config`: weight, weight_device and the device_{read,write}_{bps,iops} lists.
fn blkio_of(v: &Value, r: &mut Manifest) -> Result<(), String> {
    for (k, x) in v.map().ok_or("blkio_config: expected a map")? {
        match k.as_str() {
            "weight" => {
                let t = scalar(x, "blkio_config.weight")?;
                t.parse::<u32>()
                    .map_err(|_| format!("blkio_config.weight: invalid number: {t}"))?;
                r.limits.set("blkio_weight", t);
            }
            "weight_device" | "device_read_bps" | "device_write_bps" | "device_read_iops"
            | "device_write_iops" => {
                let key = match k.as_str() {
                    "weight_device" => "blkio_weight_device",
                    "device_read_bps" => "read_bps",
                    "device_write_bps" => "write_bps",
                    "device_read_iops" => "read_iops",
                    _ => "write_iops",
                };
                for item in x
                    .list()
                    .ok_or_else(|| format!("blkio_config.{k}: expected a list"))?
                {
                    let m = item
                        .map()
                        .ok_or_else(|| format!("blkio_config.{k}: expected path and rate"))?;
                    let get = |n: &str| {
                        m.iter()
                            .find(|(a, _)| a == n)
                            .and_then(|(_, v)| v.text())
                            .map(str::to_string)
                    };
                    let path = get("path").ok_or_else(|| format!("blkio_config.{k}: no path"))?;
                    let rate = get(if key == "blkio_weight_device" {
                        "weight"
                    } else {
                        "rate"
                    })
                    .ok_or_else(|| format!("blkio_config.{k}: no rate"))?;
                    let n = if key.ends_with("iops") || key == "blkio_weight_device" {
                        rate.parse::<u64>()
                            .map_err(|_| format!("blkio_config.{k}: invalid rate {rate}"))?
                    } else {
                        size(&rate)
                            .or_else(|_| rate.parse::<u64>().map_err(|e| e.to_string()))
                            .map_err(|_| format!("blkio_config.{k}: invalid rate {rate}"))?
                    };
                    r.limits.add(key, format!("{path}:{n}"));
                }
            }
            other => return Err(format!("blkio_config: unsupported key: {other}")),
        }
    }
    Ok(())
}

/// Brings the values the manifest keeps elsewhere (memory, pids, cpu) into the table the
/// guest reads, then checks them together like the Docker daemon does.
/// Fixed addresses and MAC, with the daemon's errors.
fn check_addresses(r: &Manifest) -> Result<(), String> {
    if !r.ipv4.is_empty() && r.ipv4.parse::<std::net::Ipv4Addr>().is_err() {
        return Err(format!("invalid IPv4 address: {}", r.ipv4));
    }
    if !r.ipv6.is_empty() && r.ipv6.parse::<std::net::Ipv6Addr>().is_err() {
        return Err(format!("invalid IPv6 address: {}", r.ipv6));
    }
    for a in &r.link_local {
        if a.parse::<std::net::IpAddr>().is_err() {
            return Err(format!("invalid link-local address: {a}"));
        }
    }
    if !r.mac.is_empty() {
        let parts: Vec<&str> = r.mac.split([':', '-']).collect();
        let ok = parts.len() == 6
            && parts
                .iter()
                .all(|p| p.len() == 2 && u8::from_str_radix(p, 16).is_ok());
        if !ok {
            return Err(format!("invalid MAC address {}", r.mac));
        }
    }
    Ok(())
}

/// The MAC Docker gives a container: 02:42 and its IPv4 address.
pub fn mac_of(r: &Manifest, address: [u8; 4]) -> String {
    if r.mac.is_empty() {
        format!(
            "02:42:{:02x}:{:02x}:{:02x}:{:02x}",
            address[0], address[1], address[2], address[3]
        )
    } else {
        r.mac.replace('-', ":").to_ascii_lowercase()
    }
}

fn finish_limits(r: &mut Manifest) -> Result<(), String> {
    check_addresses(r)?;
    if let Some(m) = r.memory {
        r.limits.set("memory", m);
    }
    if let Some(p) = r.processes {
        r.limits.set("pids", p);
    }
    if let Some(c) = r.cpu_rate {
        r.limits.set("cpu_rate", c);
    }
    if let Some(w) = r.cpu_weight {
        r.limits.set("cpu_weight", w);
    }
    if let Some(m) = r.cpuset {
        r.limits.set("cpuset", m);
    }
    r.limits.validate()?;
    let bound = crate::caps::bounding(&r.limits)?;
    r.limits.set("cap_bnd", format!("{bound:x}"));
    let w = r.limits.warnings();
    r.warnings.extend(w);
    Ok(())
}

/// Number of processors of the machine (at most the 64 of one processor group).
fn processors() -> usize {
    std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(64)
}

/// (NanoCpus, CpuPeriod, CpuQuota) as Docker shows them for the manifest's CPU cap.
pub fn cpu_numbers(m: &Manifest) -> (u64, u64, i64) {
    match m.cpu_rate {
        Some(r) => {
            let cpus = f64::from(r) / 10_000.0 * processors() as f64;
            ((cpus * 1e9).round() as u64, 0, 0)
        }
        None => (0, 0, 0),
    }
}

/// `0,2-3` for an affinity mask.
pub fn mask_text(mask: u64) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < 64 {
        if mask >> i & 1 == 1 {
            let a = i;
            while i + 1 < 64 && mask >> (i + 1) & 1 == 1 {
                i += 1;
            }
            out.push(if a == i {
                a.to_string()
            } else {
                format!("{a}-{i}")
            });
        }
        i += 1;
    }
    out.join(",")
}

/// `0-3,5` as an affinity mask. Like Docker, a processor that does not exist is an error.
pub fn cpuset_mask(text: &str) -> Result<u64, String> {
    let n = processors();
    let mut mask = 0u64;
    for part in text.split(',') {
        let (a, b) = part.split_once('-').unwrap_or((part, part));
        let (a, b) = (
            a.trim()
                .parse::<usize>()
                .map_err(|_| format!("cpuset: invalid value: {text}"))?,
            b.trim()
                .parse::<usize>()
                .map_err(|_| format!("cpuset: invalid value: {text}"))?,
        );
        if a > b || b >= n {
            return Err(format!(
                "Requested CPUs are not available - requested {text}, available: 0-{}",
                n - 1
            ));
        }
        for i in a..=b {
            mask |= 1u64 << i;
        }
    }
    if mask == 0 {
        return Err(format!("cpuset: invalid value: {text}"));
    }
    Ok(mask)
}

/// Turns the CPU keys into what the Job Object takes. Docker refuses `cpus` together with
/// `cpu_period`/`cpu_quota`, and more CPUs than the machine has.
fn apply_cpu(r: &mut Manifest) -> Result<(), String> {
    let keys = std::mem::take(&mut r.cpu_keys);
    let get = |k: &str| {
        keys.iter()
            .rev()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.as_str())
    };
    let n = processors() as f64;
    let number = |k: &str, v: &str| {
        v.parse::<f64>()
            .map_err(|_| format!("{k}: invalid number: {v}"))
    };
    let mut cpus = None;
    if let Some(v) = get("cpus") {
        let c = number("cpus", v)?;
        if c < 0.0 || c > n {
            return Err(format!(
                "Range of CPUs is from 0.01 to {n:.2}, as there are only {n} CPUs available"
            ));
        }
        if c > 0.0 {
            cpus = Some(c);
        }
    }
    let (period, quota) = (get("cpu_period"), get("cpu_quota"));
    if let Some(q) = quota {
        if cpus.is_some() {
            return Err("Conflicting options: Nano CPUs and CPU Period cannot both be set".into());
        }
        let q = number("cpu_quota", q)?;
        let p = period.map_or(Ok(100_000.0), |p| number("cpu_period", p))?;
        if q > 0.0 && p > 0.0 {
            cpus = Some((q / p).min(n));
        }
    } else if period.is_some() && cpus.is_some() {
        return Err("Conflicting options: Nano CPUs and CPU Period cannot both be set".into());
    }
    if let Some(v) = get("cpu_percent") {
        let p = number("cpu_percent", v)?;
        if p > 0.0 {
            cpus = Some((p / 100.0 * n).min(n));
        }
    }
    r.cpu_rate = cpus
        .map(|c| ((c / n * 10_000.0).round() as u32).clamp(1, 10_000))
        .filter(|rate| *rate < 10_000);
    if let Some(v) = get("cpu_shares") {
        let s = number("cpu_shares", v)?;
        if s > 0.0 {
            r.limits.set("cpu_shares", s as u64);
            // Windows weights go from 1 to 9 (5 is the default): Docker's 1024 is the middle.
            r.cpu_weight = Some(((s / 1024.0 * 5.0).round() as u32).clamp(1, 9));
        }
    }
    if let Some(v) = get("cpuset") {
        if !v.is_empty() {
            r.cpuset = Some(cpuset_mask(v)?);
        }
    } else if let Some(v) = get("cpu_count") {
        let c = number("cpu_count", v)? as usize;
        if c > 0 && c < processors() {
            r.cpuset = Some((1u64 << c) - 1);
        }
    }
    Ok(())
}

/// RFC 1123 style name (container name, hostname, domain name).
fn name_of(s: &str, location: &str) -> Result<String, String> {
    let ok = !s.is_empty()
        && s.len() <= 253
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if ok {
        Ok(s.to_string())
    } else {
        Err(format!("{location}: invalid name: {s}"))
    }
}

/// Text or list of texts.
fn strings_of(v: &Value, location: &str) -> Result<Vec<String>, String> {
    match v {
        Value::Scalar(s) => Ok(vec![s.clone()]),
        Value::List(l) => l
            .iter()
            .map(|x| scalar(x, location).map(str::to_string))
            .collect(),
        Value::Map(_) => Err(format!("{location}: expected text or a list")),
    }
}

/// Map `K: V` or list `K=V` (labels).
fn pairs_of(v: &Value, location: &str) -> Result<Vec<(String, String)>, String> {
    match v {
        Value::Map(m) => m
            .iter()
            .map(|(k, x)| Ok((k.clone(), scalar(x, location)?.to_string())))
            .collect(),
        Value::List(l) => l
            .iter()
            .map(|x| {
                let t = scalar(x, location)?;
                let (k, val) = t.split_once('=').unwrap_or((t, ""));
                Ok((k.to_string(), val.to_string()))
            })
            .collect(),
        Value::Scalar(_) => Err(format!("{location}: expected a map or a list")),
    }
}

/// `extra_hosts`: `name=ip`, `name:ip` or a map `name: ip`.
fn hosts_of(v: &Value) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    match v {
        Value::Map(m) => {
            for (k, x) in m {
                out.push((k.clone(), scalar(x, "extra_hosts")?.to_string()));
            }
        }
        Value::List(l) => {
            for x in l {
                let t = scalar(x, "extra_hosts")?;
                let (h, ip) = t
                    .split_once('=')
                    .or_else(|| t.split_once(':'))
                    .ok_or_else(|| format!("extra_hosts: invalid item: {t}"))?;
                out.push((h.to_string(), ip.trim_matches(['[', ']']).to_string()));
            }
        }
        Value::Scalar(_) => return Err("extra_hosts: expected a list or a map".to_string()),
    }
    Ok(out)
}

/// `env_file`: path, or list of paths / `{path, required}`.
fn env_files_of(v: &Value) -> Result<Vec<(String, bool)>, String> {
    let items: Vec<&Value> = match v {
        Value::List(l) => l.iter().collect(),
        _ => vec![v],
    };
    items
        .into_iter()
        .map(|i| match i {
            Value::Scalar(s) => Ok((s.clone(), true)),
            Value::Map(m) => {
                let mut path = None;
                let mut required = true;
                for (k, x) in m {
                    match k.as_str() {
                        "path" => path = Some(scalar(x, "env_file.path")?.to_string()),
                        "required" => required = boolean(scalar(x, "env_file.required")?)?,
                        "format" => {}
                        other => return Err(format!("env_file: unsupported key: {other}")),
                    }
                }
                Ok((path.ok_or("env_file: missing path")?, required))
            }
            Value::List(_) => Err("env_file: invalid item".to_string()),
        })
        .collect()
}

/// Signal by name (`SIGTERM`, `TERM`) or number.
pub fn signal_number(s: &str) -> Result<u32, String> {
    signal_of(s)
}

fn signal_of(s: &str) -> Result<u32, String> {
    if let Ok(n) = s.parse::<u32>() {
        return if (1..=64).contains(&n) {
            Ok(n)
        } else {
            Err(format!("stop_signal: invalid signal: {s}"))
        };
    }
    const NAMES: [(&str, u32); 22] = [
        ("HUP", 1),
        ("INT", 2),
        ("QUIT", 3),
        ("ILL", 4),
        ("TRAP", 5),
        ("ABRT", 6),
        ("BUS", 7),
        ("FPE", 8),
        ("KILL", 9),
        ("USR1", 10),
        ("SEGV", 11),
        ("USR2", 12),
        ("PIPE", 13),
        ("ALRM", 14),
        ("TERM", 15),
        ("CHLD", 17),
        ("CONT", 18),
        ("STOP", 19),
        ("TSTP", 20),
        ("TTIN", 21),
        ("TTOU", 22),
        ("WINCH", 28),
    ];
    let t = s.to_ascii_uppercase();
    let t = t.strip_prefix("SIG").unwrap_or(&t);
    NAMES
        .iter()
        .find(|(n, _)| *n == t)
        .map(|(_, v)| *v)
        .ok_or_else(|| format!("stop_signal: unknown signal: {s}"))
}

/// Content of an env file (`KEY=VALUE`, `#` comments, `export`, quotes). A key without `=` is
/// inherited from the host environment, like Compose.
pub fn parse_env_file(text: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        let l = l.strip_prefix("export ").unwrap_or(l).trim_start();
        let (k, v) = match l.split_once('=') {
            Some((k, v)) => (k.trim(), Some(v.trim())),
            None => (l, None),
        };
        let value = match v {
            Some(v) => {
                let q = v.chars().next().filter(|c| matches!(c, '"' | '\''));
                match q {
                    Some(q) if v.len() >= 2 && v.ends_with(q) => v[1..v.len() - 1].to_string(),
                    // Unquoted: an inline comment starts at " #".
                    _ => v.split(" #").next().unwrap_or("").trim_end().to_string(),
                }
            }
            None => match std::env::var(k) {
                Ok(x) => x,
                Err(_) => continue,
            },
        };
        out.retain(|(x, _)| x != k);
        out.push((k.to_string(), value));
    }
    out
}

/// Compose interpolation: `$VAR`, `${VAR}`, `${VAR:-d}`, `${VAR-d}`, `${VAR:?e}`, `${VAR?e}`,
/// `${VAR:+r}`, `${VAR+r}` and `$$`. `vars` gives the value of a variable.
/// A document whose values are final, as Compose text: a `$` in them stays a `$` when read.
pub fn literal_text(doc: &serde_json::Value) -> String {
    serde_json::to_string_pretty(doc)
        .unwrap_or_default()
        .replace('$', "$$")
}

pub fn interpolate(text: &str, vars: &dyn Fn(&str) -> Option<String>) -> Result<String, String> {
    let c: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let is_name = |ch: char| ch.is_ascii_alphanumeric() || ch == '_';
    while i < c.len() {
        if c[i] != '$' {
            out.push(c[i]);
            i += 1;
            continue;
        }
        match c.get(i + 1) {
            Some('$') => {
                out.push('$');
                i += 2;
            }
            Some('{') => {
                let end = c[i..]
                    .iter()
                    .position(|&x| x == '}')
                    .ok_or("interpolation: missing }")?
                    + i;
                let body: String = c[i + 2..end].iter().collect();
                let n = body.find(|ch: char| !is_name(ch)).unwrap_or(body.len());
                let (name, op) = body.split_at(n);
                if name.is_empty() {
                    return Err(format!("interpolation: invalid expression: ${{{body}}}"));
                }
                let value = vars(name);
                let set = value.is_some();
                let non_empty = value.as_deref().is_some_and(|v| !v.is_empty());
                let text_of = |s: &str| s.to_string();
                let result = if op.is_empty() {
                    value.unwrap_or_default()
                } else if let Some(d) = op.strip_prefix(":-") {
                    if non_empty {
                        value.unwrap_or_default()
                    } else {
                        text_of(d)
                    }
                } else if let Some(d) = op.strip_prefix('-') {
                    if set {
                        value.unwrap_or_default()
                    } else {
                        text_of(d)
                    }
                } else if let Some(m) = op.strip_prefix(":?") {
                    if non_empty {
                        value.unwrap_or_default()
                    } else {
                        return Err(format!("{name}: {m}"));
                    }
                } else if let Some(m) = op.strip_prefix('?') {
                    if set {
                        value.unwrap_or_default()
                    } else {
                        return Err(format!("{name}: {m}"));
                    }
                } else if let Some(r) = op.strip_prefix(":+") {
                    if non_empty { text_of(r) } else { String::new() }
                } else if let Some(r) = op.strip_prefix('+') {
                    if set { text_of(r) } else { String::new() }
                } else {
                    return Err(format!("interpolation: invalid expression: ${{{body}}}"));
                };
                out.push_str(&result);
                i = end + 1;
            }
            Some(&ch) if is_name(ch) && !ch.is_ascii_digit() => {
                let mut j = i + 1;
                while j < c.len() && is_name(c[j]) {
                    j += 1;
                }
                let name: String = c[i + 1..j].iter().collect();
                out.push_str(&vars(&name).unwrap_or_default());
                i = j;
            }
            _ => {
                return Err("interpolation: invalid $ (write $$ for a literal dollar)".to_string());
            }
        }
    }
    Ok(out)
}

fn service(m: &[(String, Value)]) -> Result<Manifest, String> {
    let mut r = Manifest::default();
    for (k, v) in m {
        match k.as_str() {
            "image" => r.image = scalar(v, k)?.to_string(),
            "container_name" => r.container_name = name_of(scalar(v, k)?, k)?,
            "hostname" => r.hostname = name_of(scalar(v, k)?, k)?,
            "domainname" => r.domainname = name_of(scalar(v, k)?, k)?,
            "env_file" => r.env_files = env_files_of(v)?,
            "labels" => r.labels = pairs_of(v, k)?,
            "extra_hosts" => r.hosts = hosts_of(v)?,
            "dns" => r.dns = strings_of(v, k)?,
            "dns_search" => r.dns_search = strings_of(v, k)?,
            "init" => {
                r.init = boolean(scalar(v, k)?)?;
            }
            "read_only" => r.read_only = boolean(scalar(v, k)?)?,
            "tty" => r.tty = boolean(scalar(v, k)?)?,
            "stdin_open" => r.stdin_open = boolean(scalar(v, k)?)?,
            "build" => r.build = Some(build_of(v)?),
            "profiles" => r.profiles = strings_of(v, k)?,
            "scale" => {
                let t = scalar(v, k)?;
                r.replicas = Some(
                    t.parse()
                        .map_err(|_| format!("scale: invalid number: {t}"))?,
                );
            }
            "deploy" => deploy_of(v, &mut r, m.iter().any(|(n, _)| n == "restart"))?,
            "links" | "external_links" => links_of(v, &mut r.links)?,
            "volumes_from" => volumes_from_of(v, &mut r.volumes_from)?,
            "post_start" => r.post_start = hooks_of(v, k)?,
            "pre_stop" => r.pre_stop = hooks_of(v, k)?,
            "develop" => develop_of(v, &mut r)?,
            "dns_opt" => r.dns_opt = strings_of(v, k)?,
            "logging" => {
                let mut options: Vec<(String, String)> = Vec::new();
                for (key, val) in v.map().ok_or("logging: expected a map")? {
                    match key.as_str() {
                        "driver" => r.logging = scalar(val, "logging.driver")?.to_string(),
                        "options" => {
                            for (name, o) in val.map().ok_or("logging.options: expected a map")? {
                                options.push((name.clone(), scalar_or_empty(o).to_string()));
                            }
                        }
                        other => return Err(format!("logging: unsupported key: {other}")),
                    }
                }
                log_options(&mut r, &options)?;
            }
            "platform" => {
                let t = scalar(v, k)?;
                if t != "linux/amd64" && t != "linux/x86_64" {
                    return Err(format!(
                        "platform: {t} is not supported (Elfo runs linux/amd64)"
                    ));
                }
            }
            "pull_policy" => {
                let t = scalar(v, k)?;
                let ok = matches!(
                    t,
                    "always"
                        | "never"
                        | "missing"
                        | "if_not_present"
                        | "build"
                        | "daily"
                        | "weekly"
                ) || t.starts_with("every_");
                if !ok {
                    return Err(format!("pull_policy: invalid value: {t}"));
                }
                r.pull_policy = t.to_string();
            }
            "pull_refresh_after" | "label_file" => {}
            "extends" | "secrets" | "configs" => {
                return Err(format!(
                    "{k}: must be resolved first (use `elfo compose` or a resolved file)"
                ));
            }
            "models" | "provider" => {
                return Err(format!(
                    "{k}: only `elfo compose` runs provider services and models"
                ));
            }
            "stop_signal" => r.stop_signal = Some(signal_of(scalar(v, k)?)?),
            "stop_grace_period" => {
                r.stop_grace = Some(crate::health::duration(scalar(v, k)?)?.as_secs());
            }
            "expose" => r.expose = strings_of(v, k)?,
            "x-elfo-publish-all" => r.publish_all = scalar(v, k)? == "true",
            "ulimits" => ulimits_of(v, &mut r)?,
            "shm_size" => {
                let n = size(scalar(v, k)?).map_err(|e| format!("shm_size: {e}"))?;
                r.limits.set("shm", n);
            }
            "memswap_limit" => {
                let t = scalar(v, k)?;
                let n = if t == "-1" || t == "0" {
                    t.parse::<i64>().unwrap_or(0)
                } else {
                    i64::try_from(size(t).map_err(|e| format!("memswap_limit: {e}"))?)
                        .map_err(|_| "memswap_limit: too large")?
                };
                r.limits.set("memswap", n);
            }
            "mem_reservation" => {
                let n = size(scalar(v, k)?).map_err(|e| format!("mem_reservation: {e}"))?;
                r.limits.set("reservation", n);
            }
            "mem_swappiness" => {
                let t = scalar(v, k)?;
                t.parse::<i64>()
                    .map_err(|_| format!("mem_swappiness: invalid number: {t}"))?;
                r.limits.set("swappiness", t);
            }
            "oom_score_adj" => {
                let t = scalar(v, k)?;
                t.parse::<i64>()
                    .map_err(|_| format!("oom_score_adj: invalid number: {t}"))?;
                r.limits.set("oom_score_adj", t);
            }
            "oom_kill_disable" => r.limits.set("oom_kill_disable", boolean(scalar(v, k)?)?),
            "kernel_memory" => r.limits.set("kernel_memory", scalar(v, k)?),
            "cpu_rt_runtime" | "cpu_rt_period" => {
                let n = crate::health::duration(scalar(v, k)?)
                    .map(|d| d.as_micros() as i64)
                    .or_else(|_| scalar(v, k)?.parse::<i64>().map_err(|e| e.to_string()))
                    .map_err(|_| format!("{k}: invalid value"))?;
                r.limits.set(
                    if k == "cpu_rt_runtime" {
                        "rt_runtime"
                    } else {
                        "rt_period"
                    },
                    n,
                );
            }
            "cpuset_mems" => r.limits.set("cpuset_mems", scalar(v, k)?),
            "io_max_bandwidth" => {
                let t = scalar(v, k)?;
                let n = size(t).map_err(|e| format!("io_max_bandwidth: {e}"))?;
                r.limits.set("io_max_bandwidth_all", n);
            }
            "io_max_iops" => {
                let t = scalar(v, k)?;
                t.parse::<u64>()
                    .map_err(|_| format!("io_max_iops: invalid number: {t}"))?;
                r.limits.set("io_max_iops_all", t);
            }
            "blkio_config" => blkio_of(v, &mut r)?,
            "privileged" => {
                if boolean(scalar(v, k)?)? {
                    r.limits.set("privileged", "1");
                    // All the devices of the host, as with Docker.
                    r.sound = true;
                    r.input = true;
                    // A host without the card still runs the container, as with Docker.
                    r.gpu |= crate::gpu::available();
                }
            }
            "cap_add" | "cap_drop" => {
                for c in strings_of(v, k)? {
                    r.limits.add(k, c);
                }
            }
            "security_opt" => {
                for (n, o) in strings_of(v, k)?.into_iter().enumerate() {
                    let (key, val) = o.split_once(['=', ':']).unwrap_or((o.as_str(), ""));
                    match key {
                        "no-new-privileges" => {
                            if val.is_empty() || boolean(val)? {
                                r.limits.set("no_new_privs", "1");
                            }
                        }
                        "seccomp" | "apparmor" | "label" | "systempaths" | "writable-cgroups" => {}
                        _ => return Err(format!("invalid --security-opt {}: \"{o}\"", n + 1)),
                    }
                    r.limits.add("security_opt", o);
                }
            }
            "group_add" => {
                for g in strings_of(v, k)? {
                    r.limits.add("group_add", g);
                }
            }
            "sysctls" => {
                for (n, val) in pairs_of(v, k)? {
                    let ok = n.starts_with("net.")
                        || n.starts_with("fs.mqueue.")
                        || matches!(
                            n.as_str(),
                            "kernel.msgmax"
                                | "kernel.msgmnb"
                                | "kernel.msgmni"
                                | "kernel.sem"
                                | "kernel.shmall"
                                | "kernel.shmmax"
                                | "kernel.shmmni"
                                | "kernel.shm_rmid_forced"
                        );
                    if !ok {
                        return Err(format!("sysctl \"{n}\" is not whitelisted"));
                    }
                    r.limits.add("sysctls", format!("{n}={val}"));
                }
            }
            "devices" => {
                for d in strings_of(v, k)? {
                    device_of(&d, &mut r)?;
                }
            }
            "device_cgroup_rules" => {
                for d in strings_of(v, k)? {
                    check_device_rule(&d)?;
                    r.limits.add("device_rules", d);
                }
            }
            "gpus" => {
                if gpus_of(v)? {
                    r.gpu = true;
                    r.limits.add("gpu_request", 1);
                }
            }
            "storage_opt" => {
                if !strings_of(v, k).map(|l| l.is_empty()).unwrap_or(false) {
                    return Err("--storage-opt is supported only for overlay over xfs with 'pquota' mount option".to_string());
                }
            }
            "annotations" => {
                for (n, val) in pairs_of(v, k)? {
                    r.limits.add("annotations", format!("{n}={val}"));
                }
            }
            "ipc" | "pid" | "uts" | "userns_mode" | "cgroup" | "cgroup_parent" | "runtime"
            | "isolation" => {
                let t = scalar(v, k)?;
                let ok = match k.as_str() {
                    "ipc" => {
                        matches!(t, "" | "none" | "private" | "shareable" | "host")
                            || t.starts_with("container:")
                            || t.starts_with("service:")
                    }
                    "pid" => {
                        matches!(t, "" | "host")
                            || t.starts_with("container:")
                            || t.starts_with("service:")
                    }
                    "uts" | "userns_mode" => matches!(t, "" | "host"),
                    "cgroup" => matches!(t, "" | "host" | "private"),
                    "runtime" => matches!(t, "" | "runc" | "io.containerd.runc.v2"),
                    "isolation" => matches!(t, "" | "default" | "compat"),
                    _ => true,
                };
                if !ok {
                    return Err(match k.as_str() {
                        "ipc" => format!("invalid IPC mode: {t}"),
                        "pid" => format!("invalid PID mode: {t}"),
                        "uts" => format!("invalid UTS mode: {t}"),
                        "userns_mode" => format!("invalid userns mode: {t}"),
                        "cgroup" => format!("invalid cgroup namespace mode: {t}"),
                        "runtime" => format!("unknown or invalid runtime name: {t}"),
                        _ => format!("invalid isolation '{t}' on linux"),
                    });
                }
                if !t.is_empty() {
                    r.limits.set(k, t);
                }
                if k == "uts" && t == "host" && r.hostname.is_empty() {
                    r.hostname = std::env::var("COMPUTERNAME")
                        .unwrap_or_default()
                        .to_ascii_lowercase();
                }
            }
            "x-elfo-volume-driver" => {
                let t = scalar(v, k)?;
                if !matches!(t, "" | "local") {
                    return Err(format!(
                        "error looking up volume plugin {t}: plugin \"{t}\" not found"
                    ));
                }
            }
            "x-elfo-gui" => r.gui = boolean(scalar(v, k)?)?,
            "use_api_socket" => {
                if boolean(scalar(v, k)?)? && r.api_socket.is_none() {
                    r.api_socket = Some("/var/run/docker.sock".to_string());
                }
            }
            "x-elfo-sig-proxy" => {
                if !boolean(scalar(v, k)?)? {
                    r.limits.set("sig_proxy", "0");
                }
            }
            "attach" => r.no_attach = !boolean(scalar(v, k)?)?,
            "entrypoint" => r.entrypoint = command(v, k)?,
            "command" => r.cmd = command(v, k)?,
            "working_dir" => {
                let t = scalar(v, k)?;
                if !t.starts_with('/') {
                    return Err("working_dir: must be absolute".to_string());
                }
                r.workdir = t.to_string();
            }
            "environment" => environment(v, &mut r.env)?,
            "user" => {
                r.user = scalar(v, k)?.to_string();
            }
            "volumes" => {
                let items = v.list().ok_or("volumes: expected a list")?;
                for i in items {
                    match i {
                        Value::Scalar(s) => {
                            let d = volume_short(s)?;
                            r.volumes.push(d);
                        }
                        Value::Map(mm) => volume_long(mm, &mut r)?,
                        Value::List(_) => return Err("volumes: invalid item".to_string()),
                    }
                }
                // The daemon's socket is not a file of the host: Elfo serves it itself.
                if let Some(i) = r.volumes.iter().position(|d| is_api_socket(&d.host)) {
                    r.api_socket = Some(r.volumes.remove(i).guest);
                }
                // Nor are the devices of the host and its PulseAudio socket.
                r.volumes.retain(|d| {
                    if d.host.trim_end_matches('/') == "/dev/snd" {
                        r.sound = true;
                    } else if d.host.trim_end_matches('/') == "/dev/input" {
                        r.input = true;
                    } else if d.host.trim_end_matches('/') == "/dev/dri" {
                        r.gpu = true;
                    } else if let Some(socket) = pulse_socket(&d.host, &d.guest) {
                        r.sound_sockets.push(socket);
                    } else {
                        return true;
                    }
                    false
                });
            }
            "tmpfs" => tmpfs_of(v, &mut r)?,
            "cpus" | "cpu_shares" | "cpu_period" | "cpu_quota" | "cpuset" | "cpu_count"
            | "cpu_percent" => r.cpu_keys.push((k.to_string(), scalar(v, k)?.to_string())),
            "mem_limit" => {
                r.memory = Some(size(scalar(v, k)?).map_err(|e| format!("mem_limit: {e}"))?)
            }
            "pids_limit" => {
                let t = scalar(v, k)?;
                r.processes = match t.parse::<i64>() {
                    Ok(-1) => None,
                    Ok(n) if n > 0 => {
                        Some(u32::try_from(n).map_err(|_| format!("pids_limit: {t}"))?)
                    }
                    _ => return Err(format!("pids_limit: invalid number: {t}")),
                };
            }
            "ports" => {
                for p in v.list().ok_or("ports: expected a list")? {
                    port(p, &mut r.ports)?;
                }
            }
            "networks" => {
                let mut f: [String; 4] = Default::default();
                (r.networks, r.aliases) = networks_of(v, &mut f, &mut r.link_local)?;
                let slots = [&mut r.ipv4, &mut r.ipv6, &mut r.mac, &mut r.interface];
                for (slot, val) in slots.into_iter().zip(f) {
                    if !val.is_empty() {
                        *slot = val;
                    }
                }
            }
            "ipv4_address" => r.ipv4 = scalar(v, k)?.to_string(),
            "ipv6_address" => r.ipv6 = scalar(v, k)?.to_string(),
            "mac_address" => r.mac = scalar(v, k)?.to_string(),
            "interface_name" => r.interface = scalar(v, k)?.to_string(),
            "link_local_ips" => r.link_local.extend(strings_of(v, k)?),
            "depends_on" => r.depends_on = depends_of(v)?,
            "restart" => r.restart = crate::health::Restart::parse(scalar(v, k)?)?,
            "healthcheck" => health_of(v, &mut r)?,
            "network_mode" => {
                r.network = match scalar(v, k)? {
                    "none" => Network::None,
                    "bridge" | "default" => Network::Bridge,
                    "host" => Network::Host,
                    other => match other.split_once(':') {
                        Some(("service" | "container", name)) if !name.is_empty() => {
                            r.share_network = other.to_string();
                            Network::Bridge
                        }
                        _ => return Err(format!("network_mode: {other} not supported")),
                    },
                }
            }
            "x-elfo-index" => {
                r.service_index = scalar(v, k)?.parse().map_err(|_| "x-elfo-index: invalid")?
            }
            "x-elfo-project" => r.project = scalar(v, k)?.to_string(),
            // Written by `netns::join`: the network of the container it joined.
            "x-elfo-netmode" => match scalar(v, k)? {
                "host" => r.network = Network::Host,
                "none" => r.network = Network::None,
                _ => return Err("x-elfo-netmode: invalid".to_string()),
            },
            "x-elfo-netns-ports" => r.netns_ports = scalar(v, k)?.to_string(),
            x if x.starts_with("x-") => {}
            other => return Err(format!("service key not supported yet: {other}")),
        }
    }
    // The environment of a CDI device goes over the one of the service, as in Docker.
    for (name, value) in std::mem::take(&mut r.cdi_env) {
        r.env.retain(|(k, _)| *k != name);
        r.env.push((name, value));
    }
    apply_cpu(&mut r)?;
    finish_limits(&mut r)?;
    Ok(r)
}

/// `build:`: a context (text) or a map.
pub fn build_of(v: &Value) -> Result<Build, String> {
    let mut b = Build::default();
    let m = match v {
        Value::Scalar(s) => {
            b.context.clone_from(s);
            return Ok(b);
        }
        Value::Map(m) => m,
        Value::List(_) => return Err("build: expected text or a map".to_string()),
    };
    for (k, x) in m {
        let t = |l: &str| scalar(x, &format!("build.{l}")).map(str::to_string);
        match k.as_str() {
            "context" => b.context = t("context")?,
            "dockerfile" => b.dockerfile = t("dockerfile")?,
            "dockerfile_inline" => b.inline = t("dockerfile_inline")?,
            "args" => b.args = pairs_of(x, "build.args")?,
            "target" => b.target = t("target")?,
            "labels" => b.labels = pairs_of(x, "build.labels")?,
            "tags" => b.tags = strings_of(x, "build.tags")?,
            "cache_from" => b.cache_from = strings_of(x, "build.cache_from")?,
            "no_cache" => b.no_cache = boolean(&t("no_cache")?)?,
            "pull" => b.pull = boolean(&t("pull")?)?,
            "additional_contexts" => b.contexts = pairs_of(x, "build.additional_contexts")?,
            "secrets" => {
                for s in x.list().ok_or("build.secrets: expected a list")? {
                    match s {
                        Value::Scalar(n) => b.secrets.push((n.clone(), String::new())),
                        Value::Map(mm) => {
                            let get = |key: &str| {
                                mm.iter()
                                    .find(|(n, _)| n == key)
                                    .and_then(|(_, v)| v.text())
                                    .unwrap_or("")
                                    .to_string()
                            };
                            b.secrets.push((get("source"), get("target")));
                        }
                        Value::List(_) => return Err("build.secrets: invalid item".to_string()),
                    }
                }
            }
            "platforms" => {
                for p in strings_of(x, "build.platforms")? {
                    if p != "linux/amd64" {
                        return Err(format!(
                            "build.platforms: {p} is not supported (Elfo runs linux/amd64)"
                        ));
                    }
                }
            }
            "cache_to" => b.cache_to = strings_of(x, "build.cache_to")?,
            "network" => b.network = t("network")?,
            "shm_size" => b.shm_size = t("shm_size")?,
            "extra_hosts" => b.extra_hosts = hosts_of(x)?,
            "ulimits" => {
                for (name, v) in x.map().ok_or("build.ulimits: expected a map")? {
                    let limit = match v.map() {
                        Some(m) => {
                            let part = |key: &str| {
                                m.iter()
                                    .find(|(n, _)| n == key)
                                    .and_then(|(_, v)| v.text())
                                    .unwrap_or("")
                            };
                            format!("{name}={}:{}", part("soft"), part("hard"))
                        }
                        None => format!("{name}={}", scalar(v, "build.ulimits")?),
                    };
                    b.ulimits.push(limit);
                }
            }
            // What BuildKit would grant or add: a `RUN` here already runs as the builder.
            "entitlements" | "privileged" | "isolation" | "tags_extra" => {}
            "ssh" => b.ssh = pairs_of(x, "build.ssh")?,
            "provenance" => b.provenance = t("provenance")?,
            "sbom" => b.sbom = t("sbom")?,
            other => return Err(format!("build: unsupported key: {other}")),
        }
    }
    Ok(b)
}

/// A `post_start` / `pre_stop` list.
fn hooks_of(v: &Value, location: &str) -> Result<Vec<Hook>, String> {
    let mut out = Vec::new();
    for h in v
        .list()
        .ok_or_else(|| format!("{location}: expected a list"))?
    {
        let mut hook = Hook::default();
        for (k, x) in h
            .map()
            .ok_or_else(|| format!("{location}: expected a map"))?
        {
            match k.as_str() {
                "command" => hook.command = command(x, &format!("{location}.command"))?,
                "user" => hook.user = scalar(x, k)?.to_string(),
                "working_dir" => hook.workdir = scalar(x, k)?.to_string(),
                "environment" => environment(x, &mut hook.env)?,
                "privileged" => {}
                other => return Err(format!("{location}: unsupported key: {other}")),
            }
        }
        if hook.command.is_empty() {
            return Err(format!("{location}: missing command"));
        }
        out.push(hook);
    }
    Ok(out)
}

/// `develop`: only `watch` exists.
fn develop_of(v: &Value, r: &mut Manifest) -> Result<(), String> {
    for (k, x) in v.map().ok_or("develop: expected a map")? {
        if k != "watch" {
            return Err(format!("develop: unsupported key: {k}"));
        }
        for w in x.list().ok_or("develop.watch: expected a list")? {
            let mut rule = Watch {
                initial_sync: false,
                ..Watch::default()
            };
            for (key, val) in w.map().ok_or("develop.watch: expected a map")? {
                match key.as_str() {
                    "action" => rule.action = scalar(val, key)?.to_string(),
                    "path" => rule.path = scalar(val, key)?.to_string(),
                    "target" => rule.target = scalar(val, key)?.to_string(),
                    "ignore" => rule.ignore = strings_of(val, "develop.watch.ignore")?,
                    "include" => rule.include = strings_of(val, "develop.watch.include")?,
                    "initial_sync" => rule.initial_sync = boolean(scalar(val, key)?)?,
                    "exec" => {
                        rule.exec =
                            hooks_of(&Value::List(vec![val.clone()]), "develop.watch.exec")?
                                .into_iter()
                                .next();
                    }
                    other => return Err(format!("develop.watch: unsupported key: {other}")),
                }
            }
            if !matches!(
                rule.action.as_str(),
                "sync" | "rebuild" | "restart" | "sync+restart" | "sync+exec"
            ) {
                return Err(format!("develop.watch: invalid action: {}", rule.action));
            }
            if rule.path.is_empty() {
                return Err("develop.watch: missing path".to_string());
            }
            if rule.action.starts_with("sync") && !rule.target.starts_with('/') {
                return Err("develop.watch: sync needs an absolute target".to_string());
            }
            if rule.action == "sync+exec" && rule.exec.is_none() {
                return Err("develop.watch: sync+exec needs exec".to_string());
            }
            r.watch.push(rule);
        }
    }
    Ok(())
}

/// `deploy`: what Compose applies outside Swarm (replicas, limits, restart policy).
fn deploy_of(v: &Value, r: &mut Manifest, restart_set: bool) -> Result<(), String> {
    for (k, x) in v.map().ok_or("deploy: expected a map")? {
        match k.as_str() {
            "replicas" => {
                let t = scalar(x, "deploy.replicas")?;
                r.replicas = Some(t.parse().map_err(|_| format!("deploy.replicas: {t}"))?);
            }
            "resources" => {
                for (kind, o) in x.map().ok_or("deploy.resources: expected a map")? {
                    for (key, val) in o.map().ok_or("deploy.resources: expected a map")? {
                        let t = scalar_or_empty(val);
                        match (kind.as_str(), key.as_str()) {
                            ("limits", "memory") if r.memory.is_none() => {
                                r.memory = Some(
                                    size(t).map_err(|e| format!("deploy.resources.limits: {e}"))?,
                                );
                            }
                            ("limits", "pids") => {
                                r.processes = t.parse().ok().filter(|n: &u32| *n > 0);
                            }
                            ("limits", "memory") => {}
                            ("limits", "cpus") => {
                                r.cpu_keys.push(("cpus".to_string(), t.to_string()))
                            }
                            ("reservations", "memory") => {
                                let n = size(t)
                                    .map_err(|e| format!("deploy.resources.reservations: {e}"))?;
                                r.limits.set("reservation", n);
                            }
                            // GPUs, as in `gpus`.
                            ("reservations", "devices") => {
                                if gpus_of(val)? {
                                    r.gpu = true;
                                    r.limits.add("gpu_request", 1);
                                }
                            }
                            // Compose applies neither outside Swarm.
                            ("limits", "devices") | ("reservations", "cpus") => {}
                            _ => {
                                return Err(format!("deploy.resources.{kind}.{key}: unsupported"));
                            }
                        }
                    }
                }
            }
            "restart_policy" => {
                let mut condition = "any".to_string();
                let mut attempts = None;
                for (key, val) in x.map().ok_or("deploy.restart_policy: expected a map")? {
                    match key.as_str() {
                        "condition" => condition = scalar(val, key)?.to_string(),
                        "max_attempts" => {
                            attempts = scalar(val, key)?.parse::<u32>().ok();
                        }
                        "delay" => {
                            r.pacing.delay = Some(crate::health::duration(scalar(val, key)?)?);
                        }
                        "window" => {
                            r.pacing.window = Some(crate::health::duration(scalar(val, key)?)?);
                        }
                        other => {
                            return Err(format!("deploy.restart_policy: unsupported key: {other}"));
                        }
                    }
                }
                if !restart_set {
                    r.restart = match condition.as_str() {
                        "none" => crate::health::Restart::Never,
                        "on-failure" => crate::health::Restart::InFail(attempts),
                        "any" => crate::health::Restart::Always,
                        other => return Err(format!("deploy.restart_policy.condition: {other}")),
                    };
                }
            }
            // Swarm only: Compose ignores them outside it.
            "mode" | "endpoint_mode" | "labels" | "update_config" | "rollback_config"
            | "placement" => {}
            other => return Err(format!("deploy: unsupported key: {other}")),
        }
    }
    Ok(())
}

fn scalar_or_empty(v: &Value) -> &str {
    v.text().unwrap_or("")
}

/// `links` / `external_links`: `name[:alias]`.
fn links_of(v: &Value, out: &mut Vec<(String, String)>) -> Result<(), String> {
    for l in strings_of(v, "links")? {
        let (name, alias) = l.split_once(':').unwrap_or((&l, &l));
        out.push((name.to_string(), alias.to_string()));
    }
    Ok(())
}

/// `volumes_from`: `service[:ro|rw]` or `container:name[:ro|rw]`.
fn volumes_from_of(v: &Value, out: &mut Vec<(String, bool)>) -> Result<(), String> {
    for l in strings_of(v, "volumes_from")? {
        let parts: Vec<&str> = l.split(':').collect();
        let (name, mode) = match parts.as_slice() {
            ["container", n] => (format!("container:{n}"), ""),
            ["container", n, m] => (format!("container:{n}"), *m),
            [n] => ((*n).to_string(), ""),
            [n, m] => ((*n).to_string(), *m),
            _ => return Err(format!("volumes_from: invalid format: {l}")),
        };
        match mode {
            "" | "rw" => out.push((name, false)),
            "ro" => out.push((name, true)),
            other => return Err(format!("volumes_from: unsupported mode: {other}")),
        }
    }
    Ok(())
}

/// Reads a Compose file with a single service.
pub fn parse(text: &str) -> Result<Manifest, String> {
    let mut project = parse_project(text, "")?;
    match project.services.len() {
        0 => Err("compose: no service".to_string()),
        1 => Ok(project.services.remove(0).manifest),
        _ => Err(
            "compose: several services: pick one with ELFO_SERVICE or use `compose up`".to_string(),
        ),
    }
}

/// The manifest of one service of the file, as a member of project `project`.
pub fn parse_service(text: &str, project: &str, service: &str) -> Result<Manifest, String> {
    parse_project(text, project)?
        .services
        .into_iter()
        .find(|s| s.name == service)
        .map(|s| s.manifest)
        .ok_or_else(|| format!("compose: no such service: {service}"))
}

/// Reads a whole Compose file. Each service gets its position in the project, the names of the
/// services it shares a network with (resolved to `127.77.0.<n>`) and its `depends_on` checked.
pub fn parse_project(text: &str, project: &str) -> Result<Project, String> {
    let root = yaml::parse(text).map_err(|e| format!("compose: {e}"))?;
    let Some(top) = root.map() else {
        return Err("compose: expected a map at the top level".to_string());
    };
    let mut services = None;
    let mut name = project.to_string();
    let mut internals: Vec<&str> = Vec::new();
    let mut known: Vec<&str> = Vec::new();
    for (k, v) in top {
        match k.as_str() {
            "services" => services = Some(v),
            "networks" => {
                for (net, o) in v.map().ok_or("networks: expected a map")? {
                    known.push(net);
                    let internal = o.map().is_some_and(|m| {
                        m.iter().any(|(c, x)| {
                            c == "internal" && matches!(x, Value::Scalar(t) if t == "true")
                        })
                    });
                    if internal {
                        internals.push(net);
                    }
                }
            }
            "name" if name.is_empty() => {
                name = scalar(v, "name")?.to_string();
            }
            "version" | "name" | "volumes" => {}
            x if x.starts_with("x-") => {}
            other => {
                return Err(format!("compose: top-level key not supported yet: {other}"));
            }
        }
    }
    let services = services
        .and_then(Value::map)
        .ok_or("compose: missing the services key")?;
    let mut out = Vec::new();
    for (i, (sname, v)) in services.iter().enumerate() {
        let m = v
            .map()
            .ok_or_else(|| format!("compose: service {sname}: expected a map"))?;
        let mut r = service(m).map_err(|e| format!("compose: service {sname}: {e}"))?;
        if let Some(x) = r
            .networks
            .iter()
            .find(|x| *x != "default" && !known.contains(&x.as_str()))
        {
            return Err(format!(
                "compose: service {sname}: network {x} was not declared in networks"
            ));
        }
        // With more than one network, a single external one is enough for the container to
        // reach the internet.
        if r.network == Network::Bridge
            && !r.networks.is_empty()
            && r.networks.iter().all(|x| internals.contains(&x.as_str()))
        {
            r.network = Network::Internal;
        }
        if r.project.is_empty() {
            r.project.clone_from(&name);
        }
        if r.service_index == 0 {
            r.service_index = i as u32 + 1;
        }
        out.push(Service {
            name: sname.clone(),
            manifest: r,
        });
    }
    if out.len() > 250 {
        return Err("compose: at most 250 services".to_string());
    }
    // depends_on must point at services of the file.
    for s in &out {
        for (d, _, required) in &s.manifest.depends_on {
            if *required && !out.iter().any(|o| &o.name == d) {
                return Err(format!(
                    "compose: service {}: depends_on: {d} is not defined",
                    s.name
                ));
            }
        }
    }
    check_cycles(&out)?;
    // Names: the service, its aliases and container name, for those it shares a network with.
    let nets = |m: &Manifest| -> Vec<String> {
        if m.networks.is_empty() {
            vec!["default".to_string()]
        } else {
            m.networks.clone()
        }
    };
    let snapshot: Vec<(String, Manifest)> = out
        .iter()
        .map(|s| (s.name.clone(), s.manifest.clone()))
        .collect();
    for s in &mut out {
        let mine = nets(&s.manifest);
        for (peer, pm) in &snapshot {
            if peer == &s.name
                || pm.network == Network::None
                || !nets(pm).iter().any(|n| mine.contains(n))
            {
                continue;
            }
            let address = format!("127.77.0.{}", pm.service_index);
            let mut names = vec![peer.clone()];
            names.extend(pm.aliases.iter().cloned());
            if !pm.container_name.is_empty() {
                names.push(pm.container_name.clone());
            }
            for n in names {
                s.manifest.hosts.push((n, address.clone()));
            }
        }
        // The service can also reach itself by name (a `run` container is `app` only to itself).
        if s.manifest.project != "elfo-net" {
            let address = format!("127.77.0.{}", s.manifest.service_index);
            s.manifest.hosts.push((s.name.clone(), address));
        }
    }
    Ok(Project { services: out })
}

/// Start order: dependencies first. A cycle is an error.
pub fn order(p: &Project) -> Vec<usize> {
    let mut done: Vec<usize> = Vec::new();
    while done.len() < p.services.len() {
        let before = done.len();
        for (i, s) in p.services.iter().enumerate() {
            if done.contains(&i) {
                continue;
            }
            let ready = s.manifest.depends_on.iter().all(|(d, _, _)| {
                p.services
                    .iter()
                    .position(|o| &o.name == d)
                    .is_none_or(|j| done.contains(&j))
            });
            if ready {
                done.push(i);
            }
        }
        if done.len() == before {
            break;
        }
    }
    done
}

fn check_cycles(services: &[Service]) -> Result<(), String> {
    let p = Project {
        services: services.to_vec(),
    };
    if order(&p).len() == services.len() {
        Ok(())
    } else {
        Err("compose: depends_on has a cycle".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sound_is_given_by_the_screen_or_by_its_devices() {
        use crate::audio::Access::{Play, Record};
        let of = |keys: &str| {
            let m = parse(&format!("services:\n  a:\n    image: x\n{keys}")).unwrap();
            (m.audio_access(), m.sound_sockets, m.volumes.len())
        };
        assert_eq!(of(""), (None, vec![], 0));
        assert_eq!(of("    x-elfo-gui: true\n"), (Some(Play), vec![], 0));
        assert_eq!(of("    devices: [/dev/snd]\n"), (Some(Record), vec![], 0));
        assert_eq!(
            of("    volumes: [\"/dev/snd:/dev/snd\"]\n"),
            (Some(Record), vec![], 0)
        );
        for (volume, socket) in [
            ("/run/user/1000/pulse:/run/pulse", "/run/pulse/native"),
            ("/run/user/1000/pulse/native:/tmp/sound", "/tmp/sound"),
            (
                "/tmp/pulseaudio.socket:/tmp/pulseaudio.socket",
                "/tmp/pulseaudio.socket",
            ),
        ] {
            let got = of(&format!("    volumes: [\"{volume}\"]\n"));
            assert_eq!(got, (Some(Record), vec![socket.to_string()], 0), "{volume}");
        }
    }

    #[test]
    fn privileged_gives_the_devices_of_the_host() {
        let m = parse("services:\n  a:\n    image: x\n    privileged: true\n").unwrap();
        assert!(m.sound && m.input);
        assert_eq!(m.gpu, crate::gpu::available());
    }

    #[test]
    fn full_service() {
        let m = parse(
            "services:\n  app:\n    image: app:1\n    entrypoint: /bin/app --x\n    command: [a, \"b c\"]\n    \
             working_dir: /srv\n    user: nonroot\n    environment:\n      A: 1\n      B: two=2\n    \
             volumes:\n      - \"C:\\\\my data:/data:ro\"\n      - ./out:/out\n      - type: bind\n        \
             source: /h\n        target: /h2\n        read_only: true\n        cache: 256MB\n    \
             tmpfs:\n      - /tmp\n    mem_limit: 512m\n    pids_limit: 8\n    ports:\n      - \"8080:80\"\n      - \"90:90\"\n",
        )
        .unwrap();
        assert_eq!(m.entrypoint, ["/bin/app", "--x"]);
        assert_eq!(m.cmd, ["a", "b c"]);
        assert_eq!(m.workdir, "/srv");
        assert_eq!(
            m.env,
            [("A".into(), "1".into()), ("B".into(), "two=2".into())]
        );
        assert_eq!(m.volumes[0].host, "C:\\my data");
        assert_eq!(m.volumes[0].guest, "/data");
        assert!(m.volumes[0].only_read && !m.volumes[1].only_read);
        assert_eq!(m.volumes[1].host, "./out");
        assert!(m.volumes[2].only_read);
        assert_eq!(
            m.volumes[2].cache,
            Cache::Bytes {
                bytes: 256 << 20,
                ram: false,
                path: None
            }
        );
        assert_eq!(m.tmpfs, ["/tmp"]);
        assert_eq!(m.memory, Some(512 << 20));
        assert_eq!(m.processes, Some(8));
        assert_eq!((m.image.as_str(), m.user.as_str()), ("app:1", "nonroot"));
        assert!(m.warnings.is_empty(), "{:?}", m.warnings);
        let pairs: Vec<(u16, u16)> = m.ports.iter().map(|p| (p.host, p.guest)).collect();
        assert_eq!(pairs, [(8080, 80), (90, 90)]);
        assert_eq!(m.argv(&[]), ["/bin/app", "--x", "a", "b c"]);
        assert_eq!(m.argv(&["z".into()]), ["/bin/app", "--x", "z"]);
    }

    #[test]
    fn windows_drive_in_short_form() {
        let m = parse("services:\n  a:\n    command: x\n    volumes:\n      - D:\\data:/d\n      - E:/x:/y:rw\n").unwrap();
        assert_eq!(m.volumes[0].host, "D:\\data");
        assert_eq!(m.volumes[1].host, "E:/x");
    }

    #[test]
    fn cache_in_map_form() {
        let m = parse(
            "services:\n  a:\n    command: x\n    volumes:\n      - type: bind\n        source: /h\n        target: /d\n        \
             cache: {size: 1gb, storage: ram}\n",
        )
        .unwrap();
        assert_eq!(
            m.volumes[0].cache,
            Cache::Bytes {
                bytes: 1 << 30,
                ram: true,
                path: None
            }
        );
    }

    #[test]
    fn named_volume_becomes_store_dir() {
        let m = parse(
            "services:
  a:
    command: x
    volumes:
      - data_elfo_test:/d
      - type: volume
        source: other_elfo_test
        target: /o
volumes:
  data_elfo_test:
  other_elfo_test:
",
        )
        .unwrap();
        assert!(m.volumes[0].host.ends_with("data_elfo_test"));
        assert!(std::path::Path::new(&m.volumes[1].host).is_dir());
    }

    #[test]
    fn internal_networks_and_none_mode() {
        let t = |s: &str| parse(s).expect("parse").network;
        assert_eq!(t("services:\n  a:\n    command: x\n"), Network::Bridge);
        assert_eq!(
            t("services:\n  a:\n    command: x\n    network_mode: none\n"),
            Network::None
        );
        assert_eq!(
            t("services:\n  a:\n    command: x\n    network_mode: host\n"),
            Network::Host
        );
        let base = "networks:\n  outside: {}\n  inside:\n    internal: true\nservices:\n  a:\n    command: x\n    networks:\n";
        assert_eq!(t(&format!("{base}      - inside\n")), Network::Internal);
        assert_eq!(
            t(&format!("{base}      - inside\n      - outside\n")),
            Network::Bridge
        );
    }

    #[test]
    fn compose_rejects_errors() {
        for bad in [
            "services:\n  a:\n    command: x\n    user: 1\n    who: 1\n",
            "services:\n  a:\n    command: x\n    volumes:\n      - /h:rel\n",
            "services:\n  a:\n    command: x\n    mem_limit: 0\n",
            "services:\n  a:\n    command: x\n    working_dir: rel\n",
            "services:\n  a:\n    command: x\n  b:\n    command: y\n",
            "services:\n  a:\n    command: \"open\n",
            "networks:\n  r: {}\nservices:\n  a:\n    command: x\n    networks: [other]\n",
            "command: x\n",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
}

#[cfg(test)]
mod build_tests {
    use super::*;

    #[test]
    fn build_attestations_are_values_of_the_flags() {
        let text = "services:\n  a:\n    build:\n      context: .\n      sbom: true\n      provenance: mode=max\n";
        let b = parse(text).expect("manifest").build.expect("build");
        assert_eq!(
            (b.sbom.as_str(), b.provenance.as_str()),
            ("true", "mode=max")
        );
    }

    #[test]
    fn build_ssh_is_a_list_or_a_map() {
        for text in [
            "services:\n  a:\n    build:\n      context: .\n      ssh: [default, \"k=/x\"]\n",
            "services:\n  a:\n    build:\n      context: .\n      ssh:\n        default:\n        k: /x\n",
        ] {
            let m = parse(text).expect("manifest");
            let ssh = m.build.expect("build").ssh;
            assert_eq!(
                ssh,
                [("default", ""), ("k", "/x")].map(|(a, b)| (a.to_string(), b.to_string()))
            );
        }
    }
}

#[cfg(test)]
mod interpolation_tests {
    use super::*;

    fn vars(k: &str) -> Option<String> {
        match k {
            "A" => Some("a".into()),
            "EMPTY" => Some(String::new()),
            _ => None,
        }
    }

    #[test]
    fn forms() {
        let i = |t: &str| interpolate(t, &vars);
        assert_eq!(i("$A-${A}-$$").unwrap(), "a-a-$");
        assert_eq!(i("${NO:-d}${EMPTY:-e}${EMPTY-e}${A:-x}").unwrap(), "dea");
        assert_eq!(i("${A:+yes}${NO:+yes}${EMPTY+set}").unwrap(), "yesset");
        assert!(i("${NO:?need it}").unwrap_err().contains("need it"));
        assert!(i("${EMPTY:?e}").is_err() && i("${EMPTY?e}").is_ok());
        assert!(i("cost $5").is_err());
    }

    #[test]
    fn env_file_syntax() {
        let v = parse_env_file("# c\nA=1\nexport B='x y'\nC=v # note\nA=2\n\nD=\n");
        assert_eq!(
            v,
            [
                ("B".into(), "x y".into()),
                ("C".into(), "v".into()),
                ("A".into(), "2".into()),
                ("D".into(), String::new())
            ]
        );
    }

    #[test]
    fn stop_signal_names() {
        assert_eq!(signal_of("SIGINT"), Ok(2));
        assert_eq!(signal_of("quit"), Ok(3));
        assert_eq!(signal_of("10"), Ok(10));
        assert!(signal_of("SIGNOPE").is_err());
    }
}
