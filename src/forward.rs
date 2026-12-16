//! Sockets in a container that a server outside answers: the SSH agent of
//! `RUN --mount=type=ssh`. `ELFO_FORWARD` names them, one a line:
//! `host endpoint<TAB>guest path<TAB>mode<TAB>uid<TAB>gid`.
//! The endpoint is a named pipe; the process of the container bridges a UNIX socket to it.

use crate::api::net::{Listener, bridge, connect_pipe};

pub const VAR: &str = "ELFO_FORWARD";

/// (host endpoint, the rest of the line: the socket in the guest).
fn entries() -> Vec<(String, String)> {
    let text = std::env::var(VAR).unwrap_or_default();
    text.lines()
        .filter_map(|l| l.split_once('\t'))
        .map(|(h, g)| (h.to_string(), g.to_string()))
        .collect()
}

/// Opens the UNIX socket of each endpoint, for as long as this process lives, and leaves its
/// path in the variable for the loader.
pub fn serve() -> Result<(), String> {
    let mut served = String::new();
    for (i, (host, guest)) in entries().into_iter().enumerate() {
        if !host.starts_with(r"\\.\pipe\") {
            served.push_str(&format!("{host}\t{guest}\n"));
            continue;
        }
        let folder = std::env::temp_dir().join("elfo-unix");
        std::fs::create_dir_all(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
        let socket = folder.join(format!("fwd{}-{i}", std::process::id()));
        let mut listener = Listener::open(&format!("unix://{}", socket.display()))?;
        std::thread::spawn(move || {
            while let Ok(inside) = listener.accept() {
                let host = host.clone();
                std::thread::spawn(move || match connect_pipe(&host) {
                    Ok(outside) => bridge(&inside, &outside),
                    Err(e) => eprintln!("[loader] warning: {host}: {e}"),
                });
            }
        });
        served.push_str(&format!("{}\t{guest}\n", socket.display()));
    }
    if !served.is_empty() {
        // SAFETY: the server threads do not read the environment.
        unsafe { std::env::set_var(VAR, served) };
    }
    Ok(())
}

/// Creates the guest's sockets (the loader, ready to start the program).
pub fn hand() -> Result<(), String> {
    for (host, guest) in entries() {
        let mut fields = guest.split('\t');
        let path = fields.next().unwrap_or_default();
        let mut number = || fields.next().and_then(|n| n.parse::<u32>().ok());
        let owner = (number(), number(), number());
        crate::files::socket::hand(path, host.into())
            .map_err(|e| format!("{path}: could not forward the socket (errno {})", -e))?;
        if let (Some(mode), Some(uid), Some(gid)) = owner {
            crate::files::socket::own(path, mode, uid, gid);
        }
    }
    Ok(())
}
