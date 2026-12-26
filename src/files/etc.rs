//! `/etc/hosts` and `/etc/resolv.conf` generated when the guest's root lacks them, as a
//! container engine does: the guest resolves names with the machine's DNS servers.

use std::net::IpAddr;
use std::sync::{Mutex, OnceLock};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    FIXED_INFO_W2KSP1, GetNetworkParams, IP_ADDR_STRING,
};

/// The machine's DNS servers, handed to the sandboxed copy by the loader that starts it: asking
/// Windows there would load `iphlpapi` and its dependencies into a process that is copied at each
/// `fork`.
pub const VAR_DNS: &str = "ELFO_DNS";

pub fn host_dns() -> String {
    servers().join(" ")
}

fn servers() -> Vec<String> {
    let mut size = 0u32;
    // SAFETY: with a null buffer, it only returns the required size.
    unsafe { GetNetworkParams(std::ptr::null_mut(), &mut size) };
    if size == 0 {
        return Vec::new();
    }
    // u64 for the struct's alignment.
    let mut buf = vec![0u64; (size as usize).div_ceil(8)];
    let info = buf.as_mut_ptr().cast::<FIXED_INFO_W2KSP1>();
    // SAFETY: buffer of the requested size.
    if unsafe { GetNetworkParams(info, &mut size) } != 0 {
        return Vec::new();
    }
    let mut output = Vec::new();
    // SAFETY: linked list filled in by the system inside `buf`.
    unsafe {
        let mut no: *const IP_ADDR_STRING = &(*info).DnsServerList;
        while !no.is_null() {
            let text: Vec<u8> = (*no)
                .IpAddress
                .String
                .iter()
                .map(|&c| c as u8)
                .take_while(|&c| c != 0)
                .collect();
            if !text.is_empty() {
                output.push(String::from_utf8_lossy(&text).into_owned());
            }
            no = (*no).Next;
        }
    }
    output
}

/// What the manifest adds: `extra_hosts` and the service names, `dns` and `dns_search`.
#[derive(Default)]
struct Extra {
    hosts: Vec<(String, String)>,
    dns: Vec<String>,
    search: Vec<String>,
    hostname: String,
    domain: String,
    /// Peers on the container's networks, kept current by the control thread.
    peers: Vec<(String, String)>,
    /// The lines that follow the networks, in the `/etc/hosts` of a container's own filesystem
    /// (`install`).
    written: Option<String>,
}

/// Replaces the names of the container's network peers (`/etc/hosts` shows them from now on).
/// The `@` entries are the container's own interfaces.
pub fn set_peers(peers: Vec<(String, String)>) {
    if peers.iter().any(|(h, _)| h == DETACHED) {
        crate::ports::detach();
        return;
    }
    let (own, peers): (Vec<_>, Vec<_>) = peers.into_iter().partition(|(h, _)| h.starts_with('@'));
    if !own.is_empty() {
        crate::ports::set_nics(
            own.iter()
                .filter_map(|(_, field)| crate::ports::Nic::from_field(field))
                .collect(),
        );
    }
    let mut g = EXTRA.lock().expect("etc");
    let Some(x) = g.as_mut() else {
        return;
    };
    x.peers = peers;
    let lines = lines_of(x);
    let Some(old) = x.written.as_ref().filter(|old| **old != lines) else {
        return;
    };
    // What the guest added to the file stays: only the block of the peers is replaced.
    if let Some(data) = super::contents_of("/etc/hosts") {
        let mut text = String::from_utf8_lossy(&data).into_owned();
        if !old.is_empty() {
            text = text.replacen(old.as_str(), "", 1);
        }
        text.push_str(&lines);
        super::replace_contents("/etc/hosts", text.as_bytes());
    }
    x.written = Some(lines);
}

/// The entry of the peers file that says the network this container joined is gone.
pub const DETACHED: &str = "%detached";

/// What Docker writes after the fixed lines: the links of the default bridge (`!` entries of
/// the peers) and one line for each address of the container. Other containers are not listed:
/// their names come from the DNS server.
fn lines_of(x: &Extra) -> String {
    let mut t: String = x
        .peers
        .iter()
        .filter_map(|(h, ip)| Some(format!("{ip}\t{}\n", h.strip_prefix('!')?)))
        .collect();
    if x.hostname.is_empty() {
        return t;
    }
    let names = if x.domain.is_empty() {
        x.hostname.clone()
    } else {
        format!("{}.{} {}", x.hostname, x.domain, x.hostname)
    };
    for n in crate::ports::nics() {
        let v4 = n.v4.map(|c| c.addr.to_string());
        let v6 = n.v6.map(|c| c.addr.to_string());
        for a in v4.into_iter().chain(v6) {
            t.push_str(&format!("{a}\t{names}\n"));
        }
    }
    t
}

/// A container engine mounts its own `/etc/hosts`, `/etc/hostname` and `/etc/resolv.conf` over
/// whatever the image brings. `ip` is the container's address, listed with its hostname.
/// The address of an `extra_hosts` entry: `host-gateway` is the default bridge's gateway.
fn address(ip: &str) -> String {
    match ip {
        "host-gateway" => crate::ports::HOST_GATEWAY.to_string(),
        other => other.to_string(),
    }
}

/// The start of `/etc/hosts`: the loopback's names, the multicast ones and `extra_hosts`.
fn fixed_lines(x: &Extra, host_network: bool) -> String {
    let mut t = String::from(
        "127.0.0.1\tlocalhost\n::1\tlocalhost ip6-localhost ip6-loopback\n\
         fe00::0\tip6-localnet\nff00::0\tip6-mcastprefix\nff02::1\tip6-allnodes\n\
         ff02::2\tip6-allrouters\n",
    );
    // The host network has no address of its own to name the machine with.
    if host_network && !x.hostname.is_empty() {
        t.push_str(&format!("127.0.0.1\t{}\n", x.hostname));
    }
    for (h, ip) in &x.hosts {
        let ip = address(ip);
        t.push_str(&format!("{ip}\t{h}\n"));
    }
    t
}

/// The files the runtime writes, which the containers of one network namespace have in common.
const SHARED: [&str; 3] = ["/etc/hosts", "/etc/hostname", "/etc/resolv.conf"];

/// What `share_volumes` is to mount for the container to have the [`SHARED`] files of `owner`,
/// the id of the container whose network it has: each one in memory the others mount too, so a
/// write in one is seen in all. Before the volumes are mounted, and not for a file that a volume
/// of the user is over.
pub fn shared_files(owner: &str) -> Result<Vec<(String, String, bool)>, String> {
    let mut shared = Vec::new();
    for path in SHARED {
        // Where the mount goes, and what the memory starts with when nobody has it yet.
        super::mount_file(path, b"")?;
        if super::own_file(path).is_some() {
            shared.push((path.to_string(), format!("\u{1}{owner}{path}"), false));
        }
    }
    Ok(shared)
}

/// `joined` is a container in the network of another, which wrote the files already.
pub fn install(host_network: bool, joined: bool) -> Result<(), String> {
    if joined {
        return Ok(());
    }
    let (hosts, hostname) = {
        let mut g = EXTRA.lock().expect("etc");
        let Some(x) = g.as_mut() else {
            return Ok(());
        };
        let t = fixed_lines(x, host_network);
        let lines = lines_of(x);
        let t = t + &lines;
        x.written = Some(lines);
        (t, x.hostname.clone())
    };
    let name = if hostname.is_empty() {
        "localhost"
    } else {
        &hostname
    };
    for (path, data) in [
        ("/etc/hosts", hosts.into_bytes()),
        ("/etc/hostname", format!("{name}\n").into_bytes()),
        ("/etc/resolv.conf", resolv()),
    ] {
        // In place where the file is shared: its memory is the others' too.
        if super::own_file(path).is_some() {
            super::replace_contents(path, &data);
        } else {
            super::mount_file(path, &data)?;
        }
    }
    Ok(())
}

/// The container behind an address, from the `#<service>` entries of the peers file.
pub fn peer_at(ip: IpAddr) -> Option<u32> {
    or_reload(|| known_at(ip))
}

/// Looks again after reading the peers anew: a container that just started may talk before
/// the periodic reload tells of it.
fn or_reload<T>(find: impl Fn() -> Option<T>) -> Option<T> {
    find().or_else(|| {
        reload();
        find()
    })
}

/// Reads what the engine last published for this container.
pub fn reload() {
    if let Some(p) = crate::status::current_id().and_then(crate::resources::read_hosts) {
        set_peers(p);
    }
}

fn known_at(ip: IpAddr) -> Option<u32> {
    let g = EXTRA.lock().expect("etc");
    g.as_ref()?
        .peers
        .iter()
        .filter(|(h, _)| h.starts_with('#'))
        .find(|(_, a)| a.parse() == Ok(ip))
        .and_then(|(h, _)| h[1..].parse().ok())
}

/// The address of container `service` in one family.
pub fn address_of_peer(service: u32, six: bool) -> Option<IpAddr> {
    or_reload(|| known_address(service, six))
}

fn known_address(service: u32, six: bool) -> Option<IpAddr> {
    let route = format!("#{service}");
    let g = EXTRA.lock().expect("etc");
    g.as_ref()?
        .peers
        .iter()
        .filter(|(h, _)| *h == route)
        .filter_map(|(_, a)| a.parse::<IpAddr>().ok())
        .find(|a| a.is_ipv6() == six)
}

/// The names the embedded DNS server knows: the peers on the user-defined networks and the
/// container itself.
pub fn names() -> Vec<(String, IpAddr)> {
    let g = EXTRA.lock().expect("etc");
    let Some(x) = g.as_ref() else {
        return Vec::new();
    };
    x.peers
        .iter()
        .filter(|(h, _)| !h.starts_with(['#', '!']))
        .filter_map(|(h, a)| Some((h.clone(), a.parse().ok()?)))
        .collect()
}

/// The DNS servers that names outside the networks are asked to.
pub fn forwarders() -> Vec<IpAddr> {
    let given: Vec<String> = EXTRA
        .lock()
        .expect("etc")
        .as_ref()
        .map_or_else(Vec::new, |x| x.dns.clone());
    let list = if given.is_empty() {
        std::env::var(VAR_DNS).map_or_else(
            |_| servers(),
            |v| v.split_whitespace().map(String::from).collect(),
        )
    } else {
        given
    };
    list.iter().filter_map(|s| s.parse().ok()).collect()
}

static EXTRA: Mutex<Option<Extra>> = Mutex::new(None);

/// Sets the container's own names and DNS before the guest starts.
pub fn configure(
    hosts: &[(String, String)],
    dns: &[String],
    search: &[String],
    hostname: &str,
    domain: &str,
) {
    *EXTRA.lock().expect("etc") = Some(Extra {
        hosts: hosts.to_vec(),
        dns: dns.to_vec(),
        search: search.to_vec(),
        hostname: hostname.to_string(),
        domain: domain.to_string(),
        peers: Vec::new(),
        written: None,
    });
}

fn resolv() -> Vec<u8> {
    // On a user-defined network the container asks Docker's embedded server.
    if crate::ports::nics().iter().any(|n| n.dns) {
        let search = EXTRA
            .lock()
            .expect("etc")
            .as_ref()
            .map_or_else(String::new, |x| x.search.join(" "));
        let search = if search.is_empty() {
            search
        } else {
            format!("search {search}\n")
        };
        let server = crate::ports::DNS;
        return format!("{search}nameserver {server}\noptions ndots:0\n").into_bytes();
    }
    if let Some(x) = EXTRA.lock().expect("etc").as_ref()
        && (!x.dns.is_empty() || !x.search.is_empty())
    {
        let mut t = String::new();
        if !x.search.is_empty() {
            t.push_str(&format!(
                "search {}
",
                x.search.join(" ")
            ));
        }
        let servers: Vec<String> = if x.dns.is_empty() {
            servers()
        } else {
            x.dns.clone()
        };
        for s in servers.iter().take(3) {
            t.push_str(&format!(
                "nameserver {s}
"
            ));
        }
        return t.into_bytes();
    }
    resolv_host()
}

fn hosts_file() -> Vec<u8> {
    let g = EXTRA.lock().expect("etc");
    let none = Extra::default();
    let x = g.as_ref().unwrap_or(&none);
    (fixed_lines(x, crate::ports::nics().is_empty()) + &lines_of(x)).into_bytes()
}

fn resolv_host() -> Vec<u8> {
    static TEXT: OnceLock<Vec<u8>> = OnceLock::new();
    TEXT.get_or_init(|| {
        let given = std::env::var(VAR_DNS).ok();
        let list = given.map_or_else(servers, |v| {
            v.split_whitespace().map(String::from).collect()
        });
        // musl reads at most three.
        list.iter()
            .take(3)
            .map(|s| format!("nameserver {s}\n"))
            .collect::<String>()
            .into_bytes()
    })
    .clone()
}

/// Contents of a generated file, if the path is one of them.
pub fn generated(guest: &str) -> Option<Vec<u8>> {
    match guest {
        "/etc/hosts" => Some(hosts_file()),
        "/etc/resolv.conf" => Some(resolv()),
        "/etc/hostname" => EXTRA
            .lock()
            .expect("etc")
            .as_ref()
            .filter(|x| !x.hostname.is_empty())
            .map(|x| {
                format!(
                    "{}
",
                    x.hostname
                )
                .into_bytes()
            }),
        _ => None,
    }
}
