//! The addresses of the containers on their networks: every network has a subnet (given, or
//! from Docker's default pools) and every running container an address in each of its
//! networks, fixed or the lowest free one, released when it stops.

use crate::containers as c;
use crate::ipam::{self, Cidr};
use crate::ports::Nic;
use crate::resources::{container_networks, network_meta, save_network};
use crate::shape::{Name, fixed, shared};
use serde_json::Value;
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::Memory::PAGE_READWRITE;
use windows_sys::Win32::System::Threading::{INFINITE, ReleaseMutex, WaitForSingleObject};

/// The address configuration of one network, for one family.
#[derive(Clone, Copy, Debug)]
pub struct Pool {
    pub subnet: Cidr,
    pub gateway: IpAddr,
    /// Where addresses are taken from (`--ip-range`), the subnet otherwise.
    pub range: Cidr,
}

fn text<'a>(m: &'a Value, key: &str) -> &'a str {
    m[key].as_str().unwrap_or("")
}

fn pool_of(m: &Value, six: bool) -> Option<Pool> {
    let n = if six { "6" } else { "" };
    let subnet = Cidr::parse(text(m, &format!("subnet{n}")))?;
    Some(Pool {
        subnet,
        gateway: text(m, &format!("gateway{n}"))
            .parse()
            .unwrap_or_else(|_| subnet.first()),
        range: Cidr::parse(text(m, &format!("ip_range{n}"))).unwrap_or(subnet),
    })
}

/// The IPv4 and IPv6 pools of a network.
pub fn pools(net: &str) -> (Option<Pool>, Option<Pool>) {
    let m = network_meta(net);
    let six = if m["ipv6"] == true {
        pool_of(&m, true)
    } else {
        None
    };
    (pool_of(&m, false), six)
}

/// How many asked for [`locked_for_all`], and how many of them were answered.
#[repr(C)]
struct Turns {
    asked: AtomicU64,
    answered: AtomicU64,
}
shared!(Turns { asked, answered });
// 0.2.4 and before use only the mutex that goes with the section, and leave this at zero: nobody
// is answered by them, so whoever waited for one tells the others itself.
fixed!(Turns = 0x000f_d579_4e28_22c9);

/// Runs `f` with no other process changing networks or addresses.
pub fn locked<T>(f: impl FnOnce() -> T) -> T {
    held(&lock_name(), |_| (), |(), _| f())
}

/// The same for an `f` that tells everybody all there is to tell. Who waits for its turn does not run it
/// if somebody else began to after it asked: many containers that start together would otherwise
/// each tell all the others of every one.
pub fn locked_for_all(f: impl FnOnce()) {
    for_all(&lock_name(), f);
}

fn for_all(lock: &str, f: impl FnOnce()) {
    // The memory lives while somebody holds it, and whoever waits does.
    held(
        lock,
        |turns| turns.map_or(0, |t| t.asked.fetch_add(1, SeqCst) + 1),
        |mine, turns| {
            let Some(Turns { asked, answered }) = turns else {
                return f();
            };
            if answered.load(SeqCst) < mine {
                let all = asked.load(SeqCst);
                f();
                answered.store(all, SeqCst);
            }
        },
    )
}

fn lock_name() -> String {
    let home = crate::store::home().to_string_lossy().to_lowercase();
    format!("ipam-{}", &crate::sha256::hex(home.as_bytes())[..16])
}

/// Runs `before`, waits for the lock and runs `f` with what it gave. Both get the two counters all
/// processes share.
fn held<A, T>(
    lock: &str,
    before: impl FnOnce(Option<&Turns>) -> A,
    f: impl FnOnce(A, Option<&Turns>) -> T,
) -> T {
    let Some((section, mutex)) = crate::section::with_name(&Name::<Turns>::fixed(lock)) else {
        return f(before(None), None);
    };
    let view =
        crate::section::map(&section, 0, size_of::<Turns>() as u64, PAGE_READWRITE, None).ok();
    // SAFETY: atomics at the start of the page mapped above, which starts zeroed.
    let turns = view.as_ref().map(|v| unsafe { &*(v.base as *const Turns) });
    let asked = before(turns);
    // SAFETY: the mutex just opened; released and closed below.
    unsafe { WaitForSingleObject(mutex, INFINITE) };
    let out = f(asked, turns);
    // SAFETY: held since the wait.
    unsafe {
        ReleaseMutex(mutex);
        CloseHandle(mutex);
    }
    if let Some(v) = view {
        crate::section::unmap(v.base);
    }
    out
}

/// Every subnet the networks already have.
pub fn subnets(networks: &[String]) -> Vec<Cidr> {
    let mut used: Vec<Cidr> = Cidr::parse(ipam::BRIDGE).into_iter().collect();
    for n in networks {
        let m = network_meta(n);
        used.extend(
            ["subnet", "subnet6"]
                .iter()
                .filter_map(|k| Cidr::parse(text(&m, k))),
        );
    }
    used
}

/// Gives subnets to a network made without them (or before they were recorded).
fn complete(net: &str) {
    let mut m = network_meta(net);
    if m["driver"] == "host" || m["driver"] == "null" {
        return;
    }
    let mut changed = false;
    if text(&m, "subnet").is_empty()
        && m["no_ipv4"] != true
        && let Some(p) = ipam::pool(&subnets(&crate::resources::network_names()))
    {
        m["subnet"] = Value::String(p.to_string());
        m["gateway"] = Value::String(p.first().to_string());
        changed = true;
    }
    if m["ipv6"] == true && text(&m, "subnet6").is_empty() {
        let mut seed = [0u8; 8];
        crate::sys::random(&mut seed);
        let p = ipam::ula(u64::from_le_bytes(seed));
        m["subnet6"] = Value::String(p.to_string());
        m["gateway6"] = Value::String(p.first().to_string());
        changed = true;
    }
    if changed {
        let _ = save_network(net, &m);
    }
}

/// The address the container asked for on `net`: `network connect --ip`, or the address of
/// its manifest when it belongs to the network's subnet.
pub fn fixed(name: &str, net: &str, six: bool) -> Option<IpAddr> {
    let spec = c::spec(name);
    let key = if six { "ip6" } else { "ip" };
    if let Some(a) = spec
        .get(&format!("{key}:{net}"))
        .and_then(|a| a.parse().ok())
    {
        return Some(a);
    }
    let file = std::fs::read_to_string(spec.get("file")?).ok()?;
    let m = crate::compose::parse(&file).ok()?;
    let a: IpAddr = if six { m.ipv6 } else { m.ipv4 }.parse().ok()?;
    let inside = |n: &str| {
        let (four, sixth) = pools(n);
        let pool = if six { sixth } else { four };
        pool.is_some_and(|p| p.subnet.contains(a))
    };
    if inside(net) {
        return Some(a);
    }
    // In no network's subnet: it goes to the first.
    let networks = container_networks(name);
    let first = networks.first().is_some_and(|(n, _)| n == net);
    (first && !networks.iter().any(|(n, _)| inside(n))).then_some(a)
}

fn stored(name: &str, net: &str, six: bool) -> Option<IpAddr> {
    let key = if six { "addr6" } else { "addr" };
    c::spec(name).get(&format!("{key}:{net}"))?.parse().ok()
}

fn index(name: &str) -> Option<String> {
    c::spec(name).get("index").cloned()
}

/// Gives the running containers the addresses they still lack, and releases those of the
/// stopped ones. Call inside `locked`.
pub fn allocate(running: &[String]) {
    for n in c::names() {
        if !running.contains(&n) {
            for key in c::spec(&n).keys() {
                if (key.starts_with("addr:") || key.starts_with("addr6:"))
                    && !c::spec(&n)[key].is_empty()
                {
                    c::set_spec(&n, key, "");
                }
            }
        }
    }
    for name in running {
        let mine = index(name);
        for (net, _) in container_networks(name) {
            complete(&net);
            let (four, six) = pools(&net);
            for (pool, is_six) in [(four, false), (six, true)] {
                let Some(pool) = pool else { continue };
                let want = fixed(name, &net, is_six);
                let have = stored(name, &net, is_six);
                if have.is_some() && want.is_none_or(|w| have == Some(w)) {
                    continue;
                }
                let address = want.or_else(|| {
                    // Containers that share a network namespace share the address.
                    let shared = running
                        .iter()
                        .filter(|o| *o != name && mine.is_some() && index(o) == mine)
                        .find_map(|o| stored(o, &net, is_six));
                    shared.or_else(|| {
                        let m = network_meta(&net);
                        let mut used: Vec<IpAddr> = vec![pool.subnet.first(), pool.gateway];
                        used.extend(
                            m["aux"]
                                .as_object()
                                .into_iter()
                                .flatten()
                                .filter_map(|(_, a)| a.as_str()?.parse::<IpAddr>().ok()),
                        );
                        for o in running.iter().filter(|o| *o != name) {
                            used.extend(stored(o, &net, is_six));
                            used.extend(fixed(o, &net, is_six));
                        }
                        // The subnet's first address is the gateway's place even when
                        // another is the gateway.
                        pool.range.free(&used)
                    })
                });
                if let Some(a) = address {
                    let key = if is_six { "addr6" } else { "addr" };
                    c::set_spec(name, &format!("{key}:{net}"), &a.to_string());
                }
            }
        }
    }
}

/// An address the running container has on `net`.
pub fn address(name: &str, net: &str, six: bool) -> Option<IpAddr> {
    stored(name, net, six)
}

fn mac_of(address: IpAddr) -> [u8; 6] {
    let b = match address {
        IpAddr::V4(a) => a.octets(),
        IpAddr::V6(a) => a.octets()[12..].try_into().expect("4 bytes"),
    };
    [2, 0x42, b[0], b[1], b[2], b[3]]
}

fn option(net: &str, key: &str) -> Option<String> {
    network_meta(net)["options"][key]
        .as_str()
        .map(str::to_string)
}

/// The interfaces of a container, one per network, in the order of its networks.
pub fn nics(name: &str) -> Vec<Nic> {
    let spec = c::spec(name);
    let manifest = spec
        .get("file")
        .and_then(|f| std::fs::read_to_string(f).ok())
        .and_then(|t| crate::compose::parse(&t).ok());
    let mut out: Vec<Nic> = Vec::new();
    for (net, _) in container_networks(name) {
        let (four, six) = pools(&net);
        let v4 = stored(name, &net, false).and_then(|a| {
            Some(Cidr {
                addr: a,
                prefix: four?.subnet.prefix,
            })
        });
        let v6 = stored(name, &net, true).and_then(|a| {
            Some(Cidr {
                addr: a,
                prefix: six?.subnet.prefix,
            })
        });
        let i = out.len();
        let prefix = option(&net, "com.docker.network.container_iface_prefix")
            .unwrap_or_else(|| "eth".to_string());
        let ifname = spec
            .get(&format!("ifname:{net}"))
            .filter(|n| !n.is_empty())
            .cloned()
            .or_else(|| {
                manifest
                    .as_ref()
                    .filter(|m| i == 0 && !m.interface.is_empty())
                    .map(|m| m.interface.clone())
            })
            .unwrap_or_else(|| format!("{prefix}{i}"));
        let mac = manifest
            .as_ref()
            .filter(|m| i == 0 && !m.mac.is_empty())
            .and_then(|m| {
                let bytes: Vec<u8> = m
                    .mac
                    .split(':')
                    .filter_map(|p| u8::from_str_radix(p, 16).ok())
                    .collect();
                <[u8; 6]>::try_from(bytes).ok()
            })
            .or_else(|| v4.or(v6).map(|c| mac_of(c.addr)))
            .unwrap_or([2, 0x42, 0, 0, 0, 0]);
        out.push(Nic {
            name: ifname,
            mac,
            mtu: option(&net, "com.docker.network.driver.mtu")
                .and_then(|m| m.parse().ok())
                .filter(|&m| m > 0)
                .unwrap_or(1500),
            v4,
            gw4: match four.map(|p| p.gateway) {
                Some(IpAddr::V4(g)) => Some(g),
                _ => None,
            },
            v6,
            gw6: match six.map(|p| p.gateway) {
                Some(IpAddr::V6(g)) => Some(g),
                _ => None,
            },
            dns: net != "bridge",
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Ten that ask while somebody is telling are answered by one more telling, which begins after
    /// they all asked and so knows of all of them.
    #[test]
    fn who_waits_together_is_told_once() {
        let lock = format!("ipam-test-{}", std::process::id());
        let (asked, told) = (AtomicU64::new(0), Mutex::new(Vec::new()));
        let turns = || held(&lock, |t| t.map(|t| t.asked.load(SeqCst)), |n, _| n);
        std::thread::scope(|s| {
            for_all(&lock, || {
                told.lock().unwrap().push(asked.load(SeqCst));
                for _ in 0..10 {
                    s.spawn(|| {
                        asked.fetch_add(1, SeqCst);
                        for_all(&lock, || told.lock().unwrap().push(asked.load(SeqCst)));
                    });
                }
                // The counter is read through a second view: the lock is this thread's.
                let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
                while turns() != Some(11) {
                    assert!(std::time::Instant::now() < until, "they did not ask");
                    std::thread::yield_now();
                }
            });
        });
        assert_eq!(*told.lock().unwrap(), [0, 10]);
    }
}
