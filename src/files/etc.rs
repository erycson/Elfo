//! `/etc/hosts` and `/etc/resolv.conf` generated when the guest's root lacks them, as a
//! container engine does: the guest resolves names with the machine's DNS servers.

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
    /// Peers on the container's networks, kept current by the control thread.
    peers: Vec<(String, String)>,
    /// Lines of the peers in the `/etc/hosts` of a container's own filesystem (`install`).
    written: Option<String>,
}

/// Replaces the names of the container's network peers (`/etc/hosts` shows them from now on).
pub fn set_peers(peers: Vec<(String, String)>) {
    let mut g = EXTRA.lock().expect("etc");
    let Some(x) = g.as_mut() else {
        return;
    };
    x.peers = peers;
    let lines = lines_of(&x.peers);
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

/// `#<service>` entries are routes for fixed addresses, not names.
fn lines_of(peers: &[(String, String)]) -> String {
    peers
        .iter()
        .filter(|(h, _)| !h.starts_with('#'))
        .map(|(h, ip)| format!("{ip}\t{h}\n"))
        .collect()
}

/// A container engine mounts its own `/etc/hosts`, `/etc/hostname` and `/etc/resolv.conf` over
/// whatever the image brings. `ip` is the container's address, listed with its hostname.
pub fn install(ip: &str) -> Result<(), String> {
    let (hosts, hostname) = {
        let mut g = EXTRA.lock().expect("etc");
        let Some(x) = g.as_mut() else {
            return Ok(());
        };
        let mut t =
            String::from("127.0.0.1\tlocalhost\n::1\tlocalhost ip6-localhost ip6-loopback\n");
        for (h, ip) in &x.hosts {
            t.push_str(&format!("{ip}\t{h}\n"));
        }
        let lines = lines_of(&x.peers);
        // On a user network the peers already carry the container's own line.
        let own = format!("{ip}\t{}\n", x.hostname);
        if !x.hostname.is_empty() && !lines.contains(&own) {
            t.push_str(&own);
        }
        t.push_str(&lines);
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
        super::mount_file(path, &data)?;
    }
    Ok(())
}

/// Service number behind a fixed address (`ip` in text), from the routes the peers file carries.
pub fn route_of(ip: &str) -> Option<u32> {
    let g = EXTRA.lock().expect("etc");
    g.as_ref()?
        .peers
        .iter()
        .find(|(h, a)| a == ip && h.starts_with('#'))
        .and_then(|(h, _)| h[1..].parse().ok())
}

static EXTRA: Mutex<Option<Extra>> = Mutex::new(None);

/// Sets the container's own names and DNS before the guest starts.
pub fn configure(hosts: &[(String, String)], dns: &[String], search: &[String], hostname: &str) {
    *EXTRA.lock().expect("etc") = Some(Extra {
        hosts: hosts.to_vec(),
        dns: dns.to_vec(),
        search: search.to_vec(),
        hostname: hostname.to_string(),
        peers: Vec::new(),
        written: None,
    });
}

fn resolv() -> Vec<u8> {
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
    let mut t = String::from(
        "127.0.0.1	localhost
::1	localhost ip6-localhost ip6-loopback
",
    );
    if let Some(x) = EXTRA.lock().expect("etc").as_ref() {
        if !x.hostname.is_empty() {
            t.push_str(&format!(
                "127.0.0.1	{}
",
                x.hostname
            ));
        }
        for (h, ip) in x.hosts.iter().chain(&x.peers) {
            // `#<service>` lines are routes for fixed addresses, not names.
            if h.starts_with('#') {
                continue;
            }
            t.push_str(&format!(
                "{ip}	{h}
"
            ));
        }
    }
    t.into_bytes()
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
