//! `docker run` / `docker create` options, turned into the one-service Compose file Elfo runs.
//!
//! The file is JSON (valid YAML) stored with the container record, so `start` and `restart`
//! run exactly what was asked, and every option goes through the same checks as a Compose key.

use serde_json::{Map, Value, json};

/// What the command line asked for.
pub struct Request {
    pub name: String,
    pub detach: bool,
    pub rm: bool,
    pub image: String,
    /// The service, as a Compose map.
    pub service: Value,
    /// Top-level `networks` the service uses (declared by `network create`).
    pub networks: Vec<String>,
    pub aliases: Vec<String>,
    /// `--pull`: `always`, `missing` (the default) or `never`.
    pub pull: String,
    /// `--cidfile`.
    pub cidfile: String,
    /// `--detach-keys`.
    pub detach_keys: String,
}

fn absolute(p: &str) -> String {
    let path = std::path::Path::new(p);
    if path.is_absolute() || p.starts_with('/') {
        return p.to_string();
    }
    std::env::current_dir()
        .map(|d| d.join(path).to_string_lossy().into_owned())
        .unwrap_or_else(|_| p.to_string())
}

fn push(map: &mut Map<String, Value>, key: &str, item: Value) {
    let e = map.entry(key.to_string()).or_insert_with(|| json!([]));
    if let Some(a) = e.as_array_mut() {
        a.push(item);
    }
}

/// `-v` source: a relative host path is made absolute (a name without a separator is a volume).
fn volume(spec: &str) -> String {
    let mut parts = spec.splitn(2, ':');
    let first = parts.next().unwrap_or("");
    let rest = parts.next();
    if let Some(rest) = rest
        && (first.starts_with('.') || first.starts_with('~'))
    {
        return format!("{}:{rest}", absolute(first));
    }
    spec.to_string()
}

/// `--mount type=bind,source=/a,target=/b,readonly` as a Compose long volume.
fn mount(spec: &str) -> Result<Value, String> {
    let mut m = Map::new();
    for kv in spec.split(',') {
        let (k, v) = kv.split_once('=').unwrap_or((kv, "true"));
        match k {
            "type" => {
                m.insert("type".into(), json!(v));
            }
            "source" | "src" => {
                let v = if m.get("type").and_then(Value::as_str) == Some("bind") {
                    absolute(v)
                } else {
                    v.to_string()
                };
                m.insert("source".into(), json!(v));
            }
            "target" | "destination" | "dst" => {
                m.insert("target".into(), json!(v));
            }
            "readonly" | "ro" => {
                m.insert("read_only".into(), json!(v != "false"));
            }
            "tmpfs-size" | "tmpfs-mode" => {
                let key = k.trim_start_matches("tmpfs-");
                // Docker reads the mode as octal.
                let v = if key == "mode" {
                    format!("0o{v}")
                } else {
                    v.to_string()
                };
                m.entry("tmpfs")
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
                    .ok_or("--mount: tmpfs options")?
                    .insert(key.to_string(), json!(v));
            }
            "volume-nocopy" => {
                m.entry("volume")
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
                    .ok_or("--mount: volume options")?
                    .insert("nocopy".into(), json!(v != "false"));
            }
            "volume-subpath" | "bind-propagation" => {}
            other => return Err(format!("--mount: unsupported option: {other}")),
        }
    }
    if !m.contains_key("type") {
        m.insert("type".into(), json!("volume"));
    }
    Ok(Value::Object(m))
}

/// `--health-*` and `--no-healthcheck` values.
struct HealthFlags {
    cmd: Option<String>,
    interval: Option<String>,
    timeout: Option<String>,
    retries: Option<String>,
    start: Option<String>,
    start_interval: Option<String>,
    off: bool,
}

impl HealthFlags {
    /// Does one of the `--health-*` say something, as Docker sees it? Zero is not to be given.
    fn any(&self) -> bool {
        let times = [
            &self.interval,
            &self.timeout,
            &self.retries,
            &self.start,
            &self.start_interval,
        ];
        self.cmd.as_ref().is_some_and(|c| !c.is_empty())
            || (times.into_iter().flatten()).any(|v| v.contains(|c| matches!(c, '1'..='9')))
    }
}

/// Is `policy`, the name of a restart policy, one that starts the container again?
pub fn restarts(policy: &str) -> bool {
    !matches!(policy, "" | "no" | "none")
}

const WITHOUT_EFFECT_FLAGS: [&str; 1] = ["--disable-content-trust"];

/// Parses `[OPTIONS] IMAGE [COMMAND] [ARG...]`.
pub fn parse_run(args: &[String]) -> Result<Request, String> {
    let mut svc = Map::new();
    let mut name = String::new();
    let (mut detach, mut rm) = (false, false);
    let (mut pull, mut cidfile) = (String::from("missing"), String::new());
    let mut detach_keys = String::new();
    let mut log_driver = String::new();
    let mut log_opts = Map::new();
    let mut networks: Vec<String> = Vec::new();
    let mut aliases: Vec<String> = Vec::new();
    let mut health = HealthFlags {
        cmd: None,
        interval: None,
        timeout: None,
        retries: None,
        start: None,
        start_interval: None,
        off: false,
    };
    let warnings: Vec<String> = Vec::new();
    let mut user_ip = false;
    let mut i = 0;
    let mut image = None;
    let mut exact = Map::new();
    let mut args = args.to_vec();
    while i < args.len() {
        // `-dit`, `-itv/a:/b`: the first one is a flag, and the rest is as if it came alone.
        if let [b'-', b'd' | b'i' | b't' | b'P' | b'q', next, ..] = args[i].as_bytes()
            && *next != b'='
            && args[i].is_ascii()
        {
            let rest = format!("-{}", &args[i][2..]);
            args[i].truncate(2);
            args.insert(i + 1, rest);
        }
        let a = args[i].as_str();
        if !a.starts_with('-') || a == "-" {
            image = Some(a.to_string());
            i += 1;
            break;
        }
        i += 1;
        // `--flag=value` and `-fvalue`.
        let (flag, mut inline): (String, Option<String>) = if let Some(rest) = a.strip_prefix("--")
        {
            match rest.split_once('=') {
                Some((k, v)) => (format!("--{k}"), Some(v.to_string())),
                None => (a.to_string(), None),
            }
        } else if a.len() > 2 && a.is_char_boundary(2) {
            let v = &a[2..];
            (
                a[..2].to_string(),
                Some(v.strip_prefix('=').unwrap_or(v).to_string()),
            )
        } else {
            (a.to_string(), None)
        };
        let boolean = matches!(
            flag.as_str(),
            "-d" | "--detach"
                | "--rm"
                | "-i"
                | "--interactive"
                | "-t"
                | "--tty"
                | "-P"
                | "--publish-all"
                | "--init"
                | "--read-only"
                | "--privileged"
                | "--gui"
                | "--no-healthcheck"
                | "--oom-kill-disable"
                | "--sig-proxy"
                | "--use-api-socket"
                | "--disable-content-trust"
                | "-q"
                | "--quiet"
        );
        let mut value = |inline: &mut Option<String>| -> Result<String, String> {
            if let Some(v) = inline.take() {
                return Ok(v);
            }
            i += 1;
            args.get(i - 1)
                .cloned()
                .ok_or_else(|| format!("{flag} needs a value"))
        };
        if boolean {
            let on = !matches!(inline.as_deref(), Some("false" | "0" | "no" | "off"));
            match flag.as_str() {
                "-d" | "--detach" => detach = on,
                "--rm" => rm = on,
                "-i" | "--interactive" => {
                    svc.insert("stdin_open".into(), json!(on));
                }
                "-t" | "--tty" => {
                    svc.insert("tty".into(), json!(on));
                }
                "--init" => {
                    svc.insert("init".into(), json!(on));
                }
                "--read-only" => {
                    svc.insert("read_only".into(), json!(on));
                }
                "--gui" => {
                    svc.insert("x-elfo-gui".into(), json!(on));
                }
                "--privileged" => {
                    svc.insert("privileged".into(), json!(on));
                }
                "--oom-kill-disable" => {
                    svc.insert("oom_kill_disable".into(), json!(on));
                }
                "--sig-proxy" => {
                    svc.insert("x-elfo-sig-proxy".into(), json!(on));
                }
                "--use-api-socket" => {
                    svc.insert("use_api_socket".into(), json!(on));
                }
                "--no-healthcheck" => health.off = on,
                "-P" | "--publish-all" => {
                    svc.insert("x-elfo-publish-all".into(), json!(on));
                }
                _ => {}
            }
            continue;
        }
        match flag.as_str() {
            "--name" => name = value(&mut inline)?,
            "-e" | "--env" => push(&mut svc, "environment", json!(value(&mut inline)?)),
            "--env-file" => push(&mut svc, "env_file", json!(absolute(&value(&mut inline)?))),
            "-p" | "--publish" => push(&mut svc, "ports", json!(value(&mut inline)?)),
            "--expose" => push(&mut svc, "expose", json!(value(&mut inline)?)),
            "-v" | "--volume" => push(&mut svc, "volumes", json!(volume(&value(&mut inline)?))),
            "--mount" => push(&mut svc, "volumes", mount(&value(&mut inline)?)?),
            "--tmpfs" => push(&mut svc, "tmpfs", json!(value(&mut inline)?)),
            "--network" | "--net" => {
                let n = value(&mut inline)?;
                match n.as_str() {
                    "none" | "host" | "bridge" | "default" => {
                        svc.insert("network_mode".into(), json!(n));
                    }
                    // No container has an empty name.
                    "container:" => return Err(crate::engine::no_container("")),
                    _ if crate::netns::target_of(&n).is_some() => {
                        svc.insert("network_mode".into(), json!(n));
                    }
                    _ => networks.push(n),
                }
            }
            "--network-alias" => {
                aliases.push(value(&mut inline)?);
            }
            "-h" | "--hostname" => {
                svc.insert("hostname".into(), json!(value(&mut inline)?));
            }
            "--domainname" => {
                svc.insert("domainname".into(), json!(value(&mut inline)?));
            }
            "-u" | "--user" => {
                svc.insert("user".into(), json!(value(&mut inline)?));
            }
            "-w" | "--workdir" => {
                svc.insert("working_dir".into(), json!(value(&mut inline)?));
            }
            // Exact values from the API, merged over the options.
            "--x-elfo-service" => {
                exact = serde_json::from_str(&value(&mut inline)?).map_err(|e| e.to_string())?;
            }
            "--entrypoint" => {
                let e = value(&mut inline)?;
                svc.insert("entrypoint".into(), json!(e));
            }
            "--restart" => {
                svc.insert("restart".into(), json!(value(&mut inline)?));
            }
            "--health-cmd" => health.cmd = Some(value(&mut inline)?),
            "--health-interval" => health.interval = Some(value(&mut inline)?),
            "--health-timeout" => health.timeout = Some(value(&mut inline)?),
            "--health-retries" => health.retries = Some(value(&mut inline)?),
            "--health-start-period" => health.start = Some(value(&mut inline)?),
            "--health-start-interval" => health.start_interval = Some(value(&mut inline)?),
            "-m" | "--memory" => {
                svc.insert("mem_limit".into(), json!(value(&mut inline)?));
            }
            "--pids-limit" => {
                svc.insert("pids_limit".into(), json!(value(&mut inline)?));
            }
            "--cpus" => {
                svc.insert("cpus".into(), json!(value(&mut inline)?));
            }
            "-c" | "--cpu-shares" => {
                svc.insert("cpu_shares".into(), json!(value(&mut inline)?));
            }
            "--cpu-period" => {
                svc.insert("cpu_period".into(), json!(value(&mut inline)?));
            }
            "--cpu-quota" => {
                svc.insert("cpu_quota".into(), json!(value(&mut inline)?));
            }
            "--cpuset-cpus" => {
                svc.insert("cpuset".into(), json!(value(&mut inline)?));
            }
            "--ulimit" => {
                let v = value(&mut inline)?;
                let m = svc.entry("ulimits").or_insert_with(|| json!({}));
                if let Some((k, lim)) = v.split_once('=') {
                    m[k] = json!(lim);
                }
            }
            "--memory-swap" => {
                svc.insert("memswap_limit".into(), json!(value(&mut inline)?));
            }
            "--memory-reservation" => {
                svc.insert("mem_reservation".into(), json!(value(&mut inline)?));
            }
            "--memory-swappiness" => {
                svc.insert("mem_swappiness".into(), json!(value(&mut inline)?));
            }
            "--oom-score-adj" => {
                svc.insert("oom_score_adj".into(), json!(value(&mut inline)?));
            }
            "--kernel-memory" => {
                svc.insert("kernel_memory".into(), json!(value(&mut inline)?));
            }
            "--cpuset-mems" => {
                svc.insert("cpuset_mems".into(), json!(value(&mut inline)?));
            }
            "--cpu-rt-period" => {
                svc.insert("cpu_rt_period".into(), json!(value(&mut inline)?));
            }
            "--cpu-rt-runtime" => {
                svc.insert("cpu_rt_runtime".into(), json!(value(&mut inline)?));
            }
            "--io-maxbandwidth" => {
                svc.insert("io_max_bandwidth".into(), json!(value(&mut inline)?));
            }
            "--io-maxiops" => {
                svc.insert("io_max_iops".into(), json!(value(&mut inline)?));
            }
            "--blkio-weight" => {
                let v = value(&mut inline)?;
                svc.entry("blkio_config").or_insert_with(|| json!({}))["weight"] = json!(v);
            }
            "--blkio-weight-device"
            | "--device-read-bps"
            | "--device-write-bps"
            | "--device-read-iops"
            | "--device-write-iops" => {
                let v = value(&mut inline)?;
                let (key, field) = match flag.as_str() {
                    "--blkio-weight-device" => ("weight_device", "weight"),
                    "--device-read-bps" => ("device_read_bps", "rate"),
                    "--device-write-bps" => ("device_write_bps", "rate"),
                    "--device-read-iops" => ("device_read_iops", "rate"),
                    _ => ("device_write_iops", "rate"),
                };
                let Some((path, rate)) = v.rsplit_once(':') else {
                    return Err(format!(
                        "invalid argument \"{v}\" for \"{flag}\" flag: bad format: expected PATH:RATE"
                    ));
                };
                let e = svc.entry("blkio_config").or_insert_with(|| json!({}));
                let list = e
                    .as_object_mut()
                    .expect("object")
                    .entry(key)
                    .or_insert_with(|| json!([]));
                if let Some(a) = list.as_array_mut() {
                    a.push(json!({"path": path, field: rate}));
                }
            }
            "--shm-size" => {
                svc.insert("shm_size".into(), json!(value(&mut inline)?));
            }
            "--add-host" => push(
                &mut svc,
                "extra_hosts",
                json!(value(&mut inline)?.replacen(':', "=", 1)),
            ),
            "--dns" => push(&mut svc, "dns", json!(value(&mut inline)?)),
            "--dns-search" => push(&mut svc, "dns_search", json!(value(&mut inline)?)),
            "--dns-option" | "--dns-opt" => push(&mut svc, "dns_opt", json!(value(&mut inline)?)),
            "-l" | "--label" => push(&mut svc, "labels", json!(value(&mut inline)?)),
            "--label-file" => {
                let f = value(&mut inline)?;
                let text = std::fs::read_to_string(&f).map_err(|e| format!("{f}: {e}"))?;
                for l in text
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty() && !l.starts_with('#'))
                {
                    push(&mut svc, "labels", json!(l));
                }
            }
            "--stop-signal" => {
                svc.insert("stop_signal".into(), json!(value(&mut inline)?));
            }
            "--stop-timeout" => {
                svc.insert(
                    "stop_grace_period".into(),
                    json!(format!("{}s", value(&mut inline)?)),
                );
            }
            "--ip" | "--ip6" | "--link-local-ip" => {
                let v = value(&mut inline)?;
                user_ip = true;
                match a {
                    "--ip" => {
                        svc.insert("ipv4_address".into(), json!(v));
                    }
                    "--ip6" => {
                        svc.insert("ipv6_address".into(), json!(v));
                    }
                    _ => push(&mut svc, "link_local_ips", json!(v)),
                }
            }
            "--device" => push(&mut svc, "devices", json!(value(&mut inline)?)),
            "--device-cgroup-rule" => {
                push(&mut svc, "device_cgroup_rules", json!(value(&mut inline)?))
            }
            "--gpus" => push(&mut svc, "gpus", json!(value(&mut inline)?)),
            "--storage-opt" => push(&mut svc, "storage_opt", json!(value(&mut inline)?)),
            "--annotation" => push(&mut svc, "annotations", json!(value(&mut inline)?)),
            "--ipc" => {
                svc.insert("ipc".into(), json!(value(&mut inline)?));
            }
            "--pid" => {
                svc.insert("pid".into(), json!(value(&mut inline)?));
            }
            "--uts" => {
                svc.insert("uts".into(), json!(value(&mut inline)?));
            }
            "--userns" => {
                svc.insert("userns_mode".into(), json!(value(&mut inline)?));
            }
            "--cgroupns" => {
                svc.insert("cgroup".into(), json!(value(&mut inline)?));
            }
            "--cgroup-parent" => {
                svc.insert("cgroup_parent".into(), json!(value(&mut inline)?));
            }
            "--runtime" => {
                svc.insert("runtime".into(), json!(value(&mut inline)?));
            }
            "--isolation" => {
                svc.insert("isolation".into(), json!(value(&mut inline)?));
            }
            "--volume-driver" => {
                svc.insert("x-elfo-volume-driver".into(), json!(value(&mut inline)?));
            }
            "--platform" => {
                svc.insert("platform".into(), json!(value(&mut inline)?));
            }
            "--mac-address" => {
                svc.insert("mac_address".into(), json!(value(&mut inline)?));
            }
            "--cap-add" => push(&mut svc, "cap_add", json!(value(&mut inline)?)),
            "--cap-drop" => push(&mut svc, "cap_drop", json!(value(&mut inline)?)),
            "--security-opt" => push(&mut svc, "security_opt", json!(value(&mut inline)?)),
            "--group-add" => push(&mut svc, "group_add", json!(value(&mut inline)?)),
            "--sysctl" => push(&mut svc, "sysctls", json!(value(&mut inline)?)),
            "--link" => push(&mut svc, "links", json!(value(&mut inline)?)),
            "--pull" => {
                pull = value(&mut inline)?;
                if !matches!(pull.as_str(), "always" | "missing" | "never") {
                    return Err(format!(
                        "invalid pull option: '{pull}': must be one of \"always\", \"missing\" or \"never\""
                    ));
                }
            }
            "--log-driver" => log_driver = value(&mut inline)?,
            "--log-opt" => {
                let o = value(&mut inline)?;
                let (k, v) = o.split_once('=').unwrap_or((&o, ""));
                log_opts.insert(k.to_string(), json!(v));
            }
            "--cidfile" => cidfile = value(&mut inline)?,
            "--detach-keys" => {
                detach_keys = value(&mut inline)?;
                crate::engine::detach_keys(&detach_keys)?;
            }
            "--volumes-from-ignored" => {
                value(&mut inline)?;
            }
            "--volumes-from" => push(&mut svc, "volumes_from", json!(value(&mut inline)?)),
            "-a" | "--attach" => {
                value(&mut inline)?;
            }
            x if WITHOUT_EFFECT_FLAGS.contains(&x) => {}
            x => return Err(format!("unknown option: {x} (see `elfo run --help`)")),
        }
    }
    let image = image.ok_or("`run` needs an image")?;
    if svc
        .get("network_mode")
        .and_then(Value::as_str)
        .and_then(crate::netns::target_of)
        .is_some()
    {
        if !networks.is_empty() {
            return Err(
                "conflicting options: cannot attach both user-defined and non-user-defined \
                 network-modes"
                    .into(),
            );
        }
        if !aliases.is_empty() {
            return Err(
                "network-scoped aliases are only supported for user-defined networks".into(),
            );
        }
        if user_ip {
            return Err(crate::engine::daemon(
                "user specified IP address is supported on user defined networks only",
            ));
        }
        if let Some(refused) = crate::netns::conflict(&svc) {
            return Err(crate::engine::daemon(refused));
        }
    }
    if user_ip && networks.is_empty() {
        return Err(crate::engine::daemon(
            "invalid config for network bridge: invalid endpoint settings:
user specified IP address is supported on user defined networks only",
        ));
    }
    if health.off && health.any() {
        return Err("--no-healthcheck conflicts with --health-* options".into());
    }
    if rm
        && svc
            .get("restart")
            .and_then(Value::as_str)
            .is_some_and(restarts)
    {
        return Err("Conflicting options: --restart and --rm".into());
    }
    if health.off {
        svc.insert("healthcheck".into(), json!({"disable": true}));
    } else if health.cmd.is_some()
        || health.interval.is_some()
        || health.retries.is_some()
        || health.timeout.is_some()
        || health.start.is_some()
        || health.start_interval.is_some()
    {
        let mut h = Map::new();
        if let Some(c) = health.cmd {
            h.insert("test".into(), json!(c));
        }
        for (k, v) in [
            ("interval", health.interval),
            ("timeout", health.timeout),
            ("retries", health.retries),
            ("start_period", health.start),
            ("start_interval", health.start_interval),
        ] {
            if let Some(v) = v {
                h.insert(k.into(), json!(v));
            }
        }
        svc.insert("healthcheck".into(), Value::Object(h));
    }
    if !log_driver.is_empty() || !log_opts.is_empty() {
        let mut l = Map::new();
        if !log_driver.is_empty() {
            l.insert("driver".into(), json!(log_driver));
        }
        if !log_opts.is_empty() {
            l.insert("options".into(), Value::Object(log_opts));
        }
        svc.insert("logging".into(), Value::Object(l));
    }
    svc.insert("image".into(), json!(image));
    if i < args.len() {
        svc.insert("command".into(), json!(args[i..].to_vec()));
    }
    if !warnings.is_empty() {
        svc.insert("x-elfo-warnings".into(), json!(warnings));
    }
    svc.extend(exact);
    Ok(Request {
        name,
        detach,
        rm,
        image,
        service: Value::Object(svc),
        networks,
        aliases,
        pull,
        cidfile,
        detach_keys,
    })
}

/// The Compose text of the request: one service called `app`.
pub fn compose_text(r: &Request, name: &str) -> String {
    let mut svc = r.service.clone();
    svc["container_name"] = json!(name);
    if !r.networks.is_empty() {
        let mut m = Map::new();
        for n in &r.networks {
            m.insert(n.clone(), json!({"aliases": r.aliases}));
        }
        svc["networks"] = Value::Object(m);
    }
    let mut doc = json!({"services": {"app": svc}});
    if !r.networks.is_empty() {
        let mut nets = Map::new();
        for n in &r.networks {
            nets.insert(n.clone(), json!({"external": true}));
        }
        doc["networks"] = Value::Object(nets);
    }
    // `docker run` takes its words literally: the Compose reader must not interpolate them.
    crate::compose::literal_text(&doc)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(a: &[&str]) -> Result<Request, String> {
        parse_run(&a.iter().map(|s| (*s).to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn flags_without_effect_and_health_tuning() {
        for f in ["--annotation=a=b", "-c=512", "--kernel-memory=10m"] {
            assert!(p(&[f, "img"]).is_ok(), "{f}");
        }
        // A fixed address needs a user-defined network, as in Docker.
        assert!(p(&["--ip=10.0.0.5", "img"]).is_err());
        assert!(p(&["--network=n", "--ip=10.0.0.5", "img"]).is_ok());
        // Timings alone adjust the image's check.
        assert!(p(&["--health-interval=1s", "--health-retries=2", "img"]).is_ok());
    }

    #[test]
    fn what_docker_refuses_together() {
        let refused = |a: &[&str]| p(a).err().unwrap_or_default();
        let both = "Conflicting options: --restart and --rm";
        for policy in ["always", "on-failure:3", "unless-stopped"] {
            assert_eq!(refused(&["--restart", policy, "--rm", "img"]), both);
        }
        assert!(p(&["--restart=no", "--rm", "img"]).is_ok());
        assert!(p(&["--restart=always", "--rm=false", "img"]).is_ok());
        let health = "--no-healthcheck conflicts with --health-* options";
        for flag in ["--health-cmd=true", "--health-retries=1"] {
            assert_eq!(refused(&["--no-healthcheck", flag, "img"]), health);
        }
        assert!(p(&["--no-healthcheck", "--health-retries=0", "img"]).is_ok());
    }

    #[test]
    fn options_become_compose_keys() {
        let r = p(&[
            "-d",
            "--name",
            "web",
            "-e",
            "A=1",
            "-p",
            "8080:80",
            "--restart=always",
            "-m",
            "64m",
            "img",
            "sh",
            "-c",
            "echo hi",
        ])
        .expect("parse");
        assert!(r.detach && r.name == "web" && r.image == "img");
        assert_eq!(r.service["environment"], json!(["A=1"]));
        assert_eq!(r.service["ports"], json!(["8080:80"]));
        assert_eq!(r.service["restart"], json!("always"));
        assert_eq!(r.service["mem_limit"], json!("64m"));
        assert_eq!(r.service["command"], json!(["sh", "-c", "echo hi"]));
    }

    #[test]
    fn unknown_options_and_missing_image_fail() {
        assert!(p(&["--nonsense", "img"]).is_err());
        assert!(p(&["-d"]).is_err());
        assert!(p(&["-e"]).is_err());
    }

    #[test]
    fn health_flags_and_combined_short_flags() {
        let r = p(&[
            "-it",
            "--rm",
            "--health-cmd",
            "true",
            "--health-interval=2s",
            "img",
        ])
        .expect("parse");
        assert!(r.rm && !r.detach);
        assert!(r.service["tty"] == true && r.service["stdin_open"] == true);
        assert_eq!(r.service["healthcheck"]["interval"], json!("2s"));
        let r = p(&["-dieA=1", "-w=/x", "img", "-it"]).expect("parse");
        assert!(r.detach && r.service["stdin_open"] == true);
        assert!(r.service["tty"].is_null() && r.service["working_dir"] == "/x");
        assert_eq!(r.service["environment"], json!(["A=1"]));
        assert_eq!(r.service["command"], json!(["-it"]));
    }
}
