//! Shared PID namespaces between containers (`pid: container:x`, `pid: host`). The processes live
//! in each container's table (`tree`); this module says which tables each container sees.

use crate::{containers, status, tree};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};

/// In the parent process, before the container starts: its number and how it shares.
pub fn prepare(mode: &str) -> Result<(), String> {
    let Some(id) = status::current_id() else {
        return Ok(());
    };
    let shared = match mode {
        "host" => "host",
        "" => "",
        m => {
            let target = m
                .strip_prefix("container:")
                .ok_or_else(|| format!("invalid PID mode: {m}"))?;
            let name = containers::resolve(target)
                .ok_or_else(|| format!("No such container: {target}"))?;
            if containers::running(&name).is_none() {
                return Err(format!(
                    "cannot join PID of a non running container: {target}"
                ));
            }
            if containers::running(&name).is_some_and(|t| !status::same_processes(t)) {
                return Err(format!(
                    "cannot join PID of container {target}: {}",
                    status::OTHER_VERSION
                ));
            }
            // The namespace of one that joined another is that other's.
            let theirs = containers::running(&name)
                .and_then(|t| status::all_fields(t).remove("pid_mode"))
                .unwrap_or_default();
            match theirs.as_str() {
                "host" => "host",
                "" => {
                    status::set(id, "pid_mode", &format!("container:{name}"));
                    "join"
                }
                joined => {
                    status::set(id, "pid_mode", joined);
                    "join"
                }
            }
        }
    };
    if shared == "host" {
        status::set(id, "pid_mode", "host");
        status::tell_left_out(id, "pid: host", |other, _| !status::same_processes(other));
    }
    let number = status::take_number(id);
    // SAFETY: there is still only one thread, before any loader work.
    unsafe {
        std::env::set_var(tree::VAR_PIDSLOT, number.to_string());
        match shared {
            "" => std::env::remove_var(tree::VAR_PIDNS),
            s => std::env::set_var(tree::VAR_PIDNS, s),
        }
    }
    // Outside a sandbox this process is the container: its program finds the others at once.
    if !shared.is_empty() && crate::sandbox::image_mode() == crate::sandbox::Mode::Disabled {
        crate::resources::publish_hosts();
    }
    Ok(())
}

fn file_name(id: u32) -> String {
    format!("elfo-pidns-{id}.txt")
}

/// Writes, for each container that shares a namespace, the first processes it sees. The line
/// `dead` tells a joiner that its namespace is gone.
pub fn publish(running: &[(u32, status::Fields)]) {
    let root = |(id, f): &(u32, status::Fields)| {
        f.get("root")
            .and_then(|r| r.parse::<u32>().ok())
            .unwrap_or(*id)
    };
    let mode = |f: &status::Fields| f.get("pid_mode").cloned().unwrap_or_default();
    let joined = |name: &str| format!("container:{name}");
    for entry @ (id, f) in running {
        let (Some(name), Some(ctl)) = (f.get("name"), f.get("ctl_dir")) else {
            continue;
        };
        let others = || running.iter().filter(|(x, _)| x != id);
        let text: Vec<String> = match mode(f).as_str() {
            "host" => others().map(|e| root(e).to_string()).collect(),
            "" => others()
                .filter(|(_, o)| mode(o) == joined(name))
                .map(|e| root(e).to_string())
                .collect(),
            m => {
                let target = others().find(|(_, o)| {
                    o.get("name")
                        .is_some_and(|n| joined(n) == m && entry.1.get("name") != Some(n))
                });
                match target {
                    Some(t) => std::iter::once(t)
                        .chain(others().filter(|(_, o)| mode(o) == m))
                        .map(|e| root(e).to_string())
                        .collect(),
                    None => vec!["dead".to_string()],
                }
            }
        };
        let path = std::path::Path::new(ctl).join(file_name(*id));
        let text = text.join("\n");
        let old = std::fs::read_to_string(&path).ok();
        if old.as_deref() != Some(text.as_str()) && (old.is_some() || !text.is_empty()) {
            status::replace(&path, &text);
        }
    }
}

static GONE: AtomicBool = AtomicBool::new(false);

/// In the container: takes the published list (the control thread calls it).
pub fn poll() {
    let Some(id) = status::current_id() else {
        return;
    };
    let Ok(text) = std::fs::read_to_string(status::ctl_dir().join(file_name(id))) else {
        return;
    };
    // As when the init of a namespace ends: everything in it is killed.
    if text == "dead" {
        if !GONE.swap(true, Ordering::SeqCst) {
            let mine: BTreeMap<u32, ()> = tree::pids().into_iter().map(|p| (p, ())).collect();
            let me = std::process::id();
            for &p in mine.keys().filter(|&&p| p != me) {
                tree::send_signal(p, crate::signals::Info::new(crate::signals::SIGKILL, 0, me));
            }
            crate::process::die_by_signal(crate::signals::SIGKILL);
        }
        return;
    }
    let roots: Vec<u32> = text.lines().filter_map(|l| l.parse().ok()).collect();
    let left = tree::set_peers(&roots);
    if !left.is_empty() {
        let killed = crate::process::code_by_signal(crate::signals::SIGKILL, false);
        for root in left {
            tree::abandon(root, killed);
        }
        let _p = crate::threads::port_host();
        crate::process::adopt_given();
    }
}
