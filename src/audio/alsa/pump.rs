//! Keeps the streams a program has mapped going: it reads the pointers from the status page and
//! writes samples into the ring without a system call, so someone has to move them to Windows, as
//! the card's DMA would.

use super::pcm::Pcm;
use crate::threads;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

/// The process whose thread is running, and the streams it moves.
static STREAMS: Mutex<(u32, Vec<Weak<Pcm>>)> = Mutex::new((0, Vec::new()));

pub fn watch(pcm: &Arc<Pcm>) {
    let mut streams = STREAMS.lock().unwrap_or_else(|e| e.into_inner());
    // A forked child has the list of its parent, and not its thread.
    if streams.0 != std::process::id() {
        *streams = (std::process::id(), Vec::new());
        let spawned = std::thread::Builder::new().stack_size(128 << 10).spawn(run);
        if spawned.is_err() {
            streams.0 = 0;
            return;
        }
    }
    if !streams.1.iter().any(|w| w.as_ptr() == Arc::as_ptr(pcm)) {
        streams.1.push(Arc::downgrade(pcm));
    }
}

fn run() {
    loop {
        let port = threads::port_host();
        let live: Vec<Arc<Pcm>> = {
            let mut streams = STREAMS.lock().unwrap_or_else(|e| e.into_inner());
            streams.1.retain(|w| w.strong_count() > 0);
            streams.1.iter().filter_map(Weak::upgrade).collect()
        };
        for pcm in &live {
            pcm.tick();
        }
        let idle = live.is_empty();
        drop(live);
        drop(port);
        std::thread::sleep(Duration::from_millis(if idle { 20 } else { 4 }));
    }
}
