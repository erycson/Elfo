//! `network_mode: container:x`: a container in the network namespace of another. `run`, `create`,
//! the Engine API and Compose (where `service:x` becomes `container:<id>`) all write that mode in
//! the container's file, with the other's id; [`join`] brings the other's network at each start.

use crate::containers as c;
use crate::status;
use serde_json::{Map, Value, json};

/// The container that a `network_mode` names.
pub fn target_of(mode: &str) -> Option<&str> {
    mode.strip_prefix("container:")
}

/// The `network_mode` to keep for the given one: `container:` with the other's full id.
pub fn resolve(mode: &str) -> Result<String, String> {
    let Some(given) = target_of(mode) else {
        return Ok(mode.to_string());
    };
    // An empty name is no container's, as for the daemon.
    let id = (!given.is_empty())
        .then(|| c::resolve(given))
        .flatten()
        .and_then(|n| c::read(&n).remove("id"))
        .ok_or_else(|| format!("No such container: {given}"))?;
    Ok(format!("container:{id}"))
}

/// What Docker refuses of a container that has no network of its own.
pub fn conflict(service: &Map<String, Value>) -> Option<&'static str> {
    let has = |key: &str| {
        service.get(key).is_some_and(|v| match v {
            Value::Null => false,
            Value::Bool(b) => *b,
            Value::String(s) => !s.is_empty(),
            Value::Array(a) => !a.is_empty(),
            Value::Object(o) => !o.is_empty(),
            Value::Number(_) => true,
        })
    };
    [
        (
            "hostname",
            "conflicting options: hostname and the network mode",
        ),
        (
            "extra_hosts",
            "conflicting options: custom host-to-IP mapping and the network mode",
        ),
        (
            "links",
            "conflicting options: container type network can't be used with links. This would \
             result in undefined behavior",
        ),
        ("dns", "conflicting options: dns and the network mode"),
        (
            "dns_search",
            "conflicting options: dns and the network mode",
        ),
        ("dns_opt", "conflicting options: dns and the network mode"),
        (
            "ports",
            "conflicting options: port publishing and the container type network mode",
        ),
        (
            "x-elfo-publish-all",
            "conflicting options: port publishing and the container type network mode",
        ),
        (
            "expose",
            "conflicting options: port exposing and the container type network mode",
        ),
        (
            "mac_address",
            "conflicting options: mac-address and the network mode",
        ),
    ]
    .into_iter()
    .find(|(key, _)| has(key))
    .map(|(_, message)| message)
}

/// The container whose network `name` is in: itself, unless it joined another.
pub fn owner(name: &str) -> String {
    c::spec(name)
        .get("join")
        .and_then(|id| c::resolve(id))
        .unwrap_or_else(|| name.to_string())
}

/// The field of a running container with a network of its own: the one it joined at its start.
pub const RUN_FIELD: &str = "netns_run";

/// What tells one run of the container from the next; None when it is not running.
pub fn run_of(name: &str) -> Option<String> {
    let pid = c::running(name)?;
    if status::get(pid, "died").is_some() {
        return None;
    }
    status::get(pid, "ctl_dir")
}

/// The mode of the container's file: what `inspect` shows as `HostConfig.NetworkMode`.
pub fn mode_of(name: &str) -> String {
    let spec = c::spec(name);
    let mode = spec
        .get("file")
        .and_then(|f| read(f))
        .and_then(|doc| Some(service(&doc)?.get("network_mode")?.as_str()?.to_string()));
    mode.or_else(|| {
        crate::resources::container_networks(name)
            .into_iter()
            .next()
            .map(|(n, _)| n)
    })
    .unwrap_or_else(|| "bridge".to_string())
}

/// The container that `name` was set to join is gone.
pub fn stale(name: &str) -> bool {
    target_of(&mode_of(name)).is_some_and(|id| c::resolve(id).is_none())
}

fn read(file: &str) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(file).ok()?).ok()
}

fn service(doc: &Value) -> Option<&Map<String, Value>> {
    doc["services"].as_object()?.values().next()?.as_object()
}

/// What the other container's file says that its network namespace holds.
const SHARED: [&str; 5] = ["domainname", "dns", "dns_search", "dns_opt", "extra_hosts"];

/// Before a start: a container of `network_mode: container:x` takes what `x` has now. `x` must
/// run, started by a version of Elfo that shares its network the way this one does.
pub fn join(name: &str) -> Result<(), String> {
    let Some(file) = c::spec(name).remove("file") else {
        return Ok(());
    };
    let Some(mut doc) = read(&file) else {
        return Ok(());
    };
    let mode = service(&doc).and_then(|s| s.get("network_mode")?.as_str());
    let Some(id) = mode.and_then(target_of).map(str::to_string) else {
        return Ok(());
    };
    let target = c::resolve(&id).ok_or_else(|| format!("No such container: {id}"))?;
    if target == name {
        return Err("cannot join own network".to_string());
    }
    let pid = c::running(&target).ok_or_else(|| {
        format!("Error response from daemon: cannot join network of a non running container: {id}")
    })?;
    if status::get(pid, "died").is_some() {
        return Err(format!(
            "container {id} is restarting, wait until the container is running"
        ));
    }
    let theirs = status::all_fields(pid);
    if !status::same_processes(pid)
        || !status::same_memory(pid)
        || !theirs.contains_key(crate::ipcns::NETNS_FIELD)
    {
        return Err(format!(
            "cannot join network of container {target}: {}",
            status::OTHER_VERSION
        ));
    }
    let their_file = c::spec(&target).remove("file").unwrap_or_default();
    let their_doc = read(&their_file).unwrap_or_default();
    let manifest = std::fs::read_to_string(&their_file)
        .ok()
        .and_then(|t| crate::compose::parse(&t).ok());
    // The one the target joined, if it did: interfaces, names and published ports are there.
    let root = owner(&target);
    let index = c::spec(&root)
        .remove("index")
        .filter(|i| i.parse::<u32>().is_ok());
    let root_id = c::read(&root).remove("id").unwrap_or_default();
    c::set_spec(name, "join", &root_id);
    c::set_spec(name, "index", index.as_deref().unwrap_or(""));

    let Some(mine) = doc["services"]
        .as_object_mut()
        .and_then(|s| s.values_mut().next())
        .and_then(Value::as_object_mut)
    else {
        return Ok(());
    };
    let mut put = |key: &str, value: Option<Value>| match value {
        Some(v) => {
            mine.insert(key.to_string(), v);
        }
        None => {
            mine.remove(key);
        }
    };
    put("x-elfo-index", index.as_ref().map(|i| json!(i)));
    put("x-elfo-project", index.as_ref().map(|_| json!("elfo-net")));
    put("hostname", theirs.get("hostname").map(|h| json!(h)));
    for key in SHARED {
        put(key, service(&their_doc).and_then(|s| s.get(key).cloned()));
    }
    put(
        "x-elfo-netmode",
        manifest.and_then(|m| match m.network {
            crate::compose::Network::Host => Some(json!("host")),
            crate::compose::Network::None => Some(json!("none")),
            _ => None,
        }),
    );
    let ports = c::running(&root).and_then(|p| status::get(p, "ports"));
    put("x-elfo-netns-ports", ports.map(|p| json!(p)));
    let text = serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())?;
    std::fs::write(&file, text).map_err(|e| e.to_string())
}
