//! Container network ports. The guest sees its own ports (two containers
//! can listen on 80 at the same time); on the host each one becomes a real port:
//!
//! - published (`ports: "8080:80"`): guest port 80 is host port 8080;
//! - unpublished: the system picks a free port, and only the container reaches it, through 80.
//!
//! The guest -> real table lives in files in the container's temp folder (the processes
//! are Windows processes and do not share memory) and in memory, where only the right answers stay. The
//! reverse (real -> guest) lives only in memory: `fork` inherits it, and the addresses the guest
//! sees (getsockname, accept, recvfrom) show its own port.

use crate::tree;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

static PUBLISHED: Mutex<Vec<(u16, u16)>> = Mutex::new(Vec::new());
/// `network_mode: host`: the guest's ports are the host's.
static HOST: AtomicBool = AtomicBool::new(false);
/// `none` and `internal`: the guest only reaches its own container.
static CLOSED: AtomicBool = AtomicBool::new(false);
static GOING: Mutex<Option<HashMap<u16, u16>>> = Mutex::new(None);
static BACK: Mutex<Option<HashMap<u16, u16>>> = Mutex::new(None);

fn folder() -> PathBuf {
    let p = std::env::temp_dir().join(format!("elfo-ports-{}", tree::root()));
    let _ = std::fs::create_dir_all(&p);
    p
}

/// Starts a container: (host port, guest port) pairs and the network mode.
pub fn start(published: &[(u16, u16)], network: crate::compose::Network) {
    let host = network == crate::compose::Network::Host;
    CLOSED.store(
        matches!(
            network,
            crate::compose::Network::None | crate::compose::Network::Internal
        ),
        Relaxed,
    );
    let _ =
        std::fs::remove_dir_all(std::env::temp_dir().join(format!("elfo-ports-{}", tree::root())));
    *PUBLISHED.lock().expect("ports") = published.to_vec();
    HOST.store(host, Relaxed);
    *GOING.lock().expect("ports") = None;
    *BACK.lock().expect("ports") = None;
}

fn file(guest: u16) -> PathBuf {
    folder().join(format!("g{guest}"))
}

fn real_known(guest: u16) -> Option<u16> {
    if let Some(r) = GOING
        .lock()
        .expect("ports")
        .as_ref()
        .and_then(|m| m.get(&guest))
    {
        return Some(*r);
    }
    let r: u16 = std::fs::read_to_string(file(guest))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    GOING
        .lock()
        .expect("ports")
        .get_or_insert_with(HashMap::new)
        .insert(guest, r);
    Some(r)
}

/// Host port for a guest `bind` on port `guest` (0 = the system picks).
pub fn to_bind(guest: u16) -> u16 {
    if HOST.load(Relaxed) {
        return guest;
    }
    if let Some(r) = real_known(guest) {
        return r;
    }
    PUBLISHED
        .lock()
        .expect("ports")
        .iter()
        .find(|(_, g)| *g == guest)
        .map_or(0, |(h, _)| *h)
}

/// The `bind` succeeded: `real` is the host port the guest sees as `guest`.
pub fn register(guest: u16, real: u16) {
    if HOST.load(Relaxed) || guest == real {
        return;
    }
    if GOING
        .lock()
        .expect("ports")
        .as_ref()
        .and_then(|m| m.get(&guest))
        != Some(&real)
    {
        let _ = std::fs::write(file(guest), real.to_string());
        GOING
            .lock()
            .expect("ports")
            .get_or_insert_with(HashMap::new)
            .insert(guest, real);
    }
    BACK.lock()
        .expect("ports")
        .get_or_insert_with(HashMap::new)
        .insert(real, guest);
}

/// Host port to look up when the guest connects to `guest` in its own container.
pub fn for_connection(guest: u16) -> u16 {
    if HOST.load(Relaxed) {
        return guest;
    }
    real_known(guest).unwrap_or(guest)
}

/// Port the guest sees for a real host port.
pub fn from_real(real: u16) -> u16 {
    BACK.lock()
        .expect("ports")
        .as_ref()
        .and_then(|m| m.get(&real).copied())
        .unwrap_or(real)
}

/// Closed network (`none`, `internal`): only loopback and the unspecified address; the rest is
/// `ENETUNREACH`, as on an interface with no route. Applies to every connect and sendto, and the guest
/// has no other path to the network: every syscall goes through here.
pub fn allow_destination(h: &[u8]) -> Result<(), i64> {
    if !CLOSED.load(Relaxed) || is_local(h) {
        return Ok(());
    }
    Err(-101)
}

/// Address of the container itself (loopback or any): only these go through the table.
pub fn is_local(h: &[u8]) -> bool {
    match (
        h.len(),
        h.get(..2).map(|f| u16::from_le_bytes([f[0], f[1]])),
    ) {
        (16.., Some(2)) => h[4] == 127 || h[4..8] == [0; 4],
        (28.., Some(23)) => {
            h[8..24] == [0; 16] || h[8..24] == [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tests share the global tables: one at a time.
    static SERIAL: Mutex<()> = Mutex::new(());

    #[test]
    fn round_trip() {
        let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        start(&[(18080, 80)], crate::compose::Network::Bridge);
        assert_eq!(to_bind(80), 18080);
        assert_eq!(to_bind(9000), 0);
        register(80, 18080);
        register(9000, 51234);
        assert_eq!(to_bind(9000), 51234);
        assert_eq!(for_connection(9000), 51234);
        assert_eq!(for_connection(7), 7);
        assert_eq!(from_real(51234), 9000);
        assert_eq!(from_real(1), 1);
        start(&[], crate::compose::Network::Host);
        assert_eq!(to_bind(80), 80);
    }

    #[test]
    fn closed_network_rejects_non_local() {
        let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mut ext = vec![0u8; 16];
        ext[..2].copy_from_slice(&2u16.to_le_bytes());
        ext[4..8].copy_from_slice(&[8, 8, 8, 8]);
        let mut lo = ext.clone();
        lo[4..8].copy_from_slice(&[127, 0, 0, 1]);
        start(&[], crate::compose::Network::Internal);
        assert_eq!(allow_destination(&ext), Err(-101));
        assert_eq!(allow_destination(&lo), Ok(()));
        start(&[], crate::compose::Network::Bridge);
        assert_eq!(allow_destination(&ext), Ok(()));
    }

    #[test]
    fn only_local_goes_through_the_table() {
        let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mut h = vec![0u8; 16];
        h[..2].copy_from_slice(&2u16.to_le_bytes());
        h[4..8].copy_from_slice(&[127, 0, 0, 1]);
        assert!(is_local(&h));
        h[4..8].copy_from_slice(&[8, 8, 8, 8]);
        assert!(!is_local(&h));
    }
}
