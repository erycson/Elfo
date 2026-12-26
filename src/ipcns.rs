//! Shared IPC namespaces between containers (`ipc: shareable`, `container:x`, `host`). The
//! containers of one namespace map the same common memory (`ram::common`), which holds the SysV
//! objects, the POSIX queues and /dev/shm.

use crate::{containers, status};

/// The namespace the container's common memory belongs to; unset = its own.
pub const VAR_IPCNS: &str = "ELFO_IPCNS";

/// In the parent process, before the container starts.
pub fn prepare(mode: &str) -> Result<(), String> {
    let Some(id) = status::current_id() else {
        return Ok(());
    };
    let key = match mode {
        "" | "private" | "none" => None,
        "host" => Some("host".to_string()),
        "shareable" => Some(format!("s{id}")),
        m => {
            let target = m
                .strip_prefix("container:")
                .ok_or_else(|| format!("invalid IPC mode: {m}"))?;
            let name = containers::resolve(target)
                .ok_or_else(|| format!("No such container: {target}"))?;
            let other = containers::running(&name)
                .ok_or_else(|| format!("cannot join IPC of a non running container: {target}"))?;
            let fields = status::all_fields(other);
            let key = fields.get("ipc_key").cloned().ok_or_else(|| {
                format!(
                    "can't join IPC of container {target}: non-shareable IPC \
                     (hint: use IpcMode:shareable for the donor container)"
                )
            })?;
            if !status::same_memory(other) {
                return Err(format!(
                    "cannot join IPC of container {target}: {}",
                    status::OTHER_VERSION
                ));
            }
            Some(key)
        }
    };
    if let Some(k) = &key {
        status::set(id, "ipc_key", k);
        if k == "host" {
            status::tell_left_out(id, "ipc: host", |other, f| {
                f.get("ipc_key") == Some(k) && !status::same_memory(other)
            });
        }
    }
    // Another `ELFO_HOME` is another host: its namespaces are apart.
    let home = std::env::var("ELFO_HOME").map_or(0, |h| {
        h.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, c| {
            (h ^ u64::from(c.to_ascii_lowercase())).wrapping_mul(0x0100_0000_01b3)
        })
    });
    // SAFETY: there is still only one thread, before any loader work.
    unsafe {
        match key {
            None => std::env::remove_var(VAR_IPCNS),
            Some(k) => std::env::set_var(VAR_IPCNS, format!("{home:x}-{k}")),
        }
    }
    Ok(())
}

/// The network namespace of the container, which abstract AF_UNIX names belong to.
pub const VAR_NETNS: &str = "ELFO_NETNS";

/// Field of the container's record with its network namespace, for those that join it.
pub const NETNS_FIELD: &str = "netns";

/// In the parent process: `host`, the network of another container (`share`, its `network_mode`)
/// or the container's own.
pub fn prepare_network(host: bool, share: &str, project: &str) {
    let Some(id) = status::current_id() else {
        return;
    };
    let target = share.split_once(':').and_then(|(_, t)| {
        let name =
            containers::resolve(t).or_else(|| containers::resolve(&format!("{project}-{t}-1")))?;
        containers::running(&name)
    });
    let home = crate::ram::common::home_hash();
    let netns = match target {
        _ if host => format!("{home:x}-host"),
        // The namespace of one that joined another is that other's.
        Some(t) => status::get(t, NETNS_FIELD).unwrap_or_else(|| format!("{home:x}-{t}")),
        None => format!("{home:x}-{id}"),
    };
    status::set(id, NETNS_FIELD, &netns);
    // SAFETY: there is still only one thread, before any loader work.
    unsafe { std::env::set_var(VAR_NETNS, netns) };
}
