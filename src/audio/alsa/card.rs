//! What the processes of a container share about the card: which stream holds each PCM substream
//! (a card without hardware mixing has one for playback and one for capture, and a second `open`
//! finds it busy), the lock of its state and whether the two are linked.

use crate::ram::{RamNode, common};
use crate::shape::{shapes, shared};
use crate::tree;
use std::sync::atomic::{AtomicU64, Ordering};

#[repr(C)]
struct Card {
    /// Per direction (playback, capture): the file and inode of the stream holding it.
    holder: [u64; 2],
    ino: [u64; 2],
    /// Per direction: the pid of the process changing the state of the stream.
    lock: [u64; 2],
    linked: u64,
    /// Per direction: whether the substream was claimed against the other containers.
    claimed: [u64; 2],
    /// The open descriptors of the sequencer and raw MIDI: number, file and inode.
    midi: [[u64; 3]; 64],
}
shared!(Card {
    holder,
    ino,
    lock,
    linked,
    claimed,
    midi
});

/// What is kept in the common memory.
pub const KEPT: &[u64] = shapes!(Card);

/// With the common memory locked.
fn card() -> &'static mut Card {
    let root = common::sound_root();
    // SAFETY: field of the header; the block is zeroed and lives as long as the container.
    unsafe {
        if *root == 0 {
            *root = common::sure(|| common::allocate_of::<Card>(0));
        }
        &mut *(*root as *mut Card)
    }
}

/// The file of the stream that holds the substream, if a live process has it open.
pub fn holder(capture: bool) -> Option<u64> {
    let _t = common::lock();
    let (c, i) = (card(), usize::from(capture));
    (c.holder[i] != 0 && RamNode::kept_open(c.holder[i], c.ino[i])).then(|| c.holder[i])
}

/// Takes the substream for the stream whose file is `pages`, if it is free here and in the
/// other containers.
pub fn claim(capture: bool, pages: &RamNode) -> bool {
    if holder(capture).is_some() || !super::midi::claim(capture) {
        return false;
    }
    let _t = common::lock();
    if holder(capture).is_some() {
        return false;
    }
    let (c, i) = (card(), usize::from(capture));
    (c.holder[i], c.ino[i]) = (pages.number(), pages.meta.ino);
    (c.linked, c.claimed[i]) = (0, 1);
    true
}

pub fn release(capture: bool, pages: &RamNode) {
    {
        let _t = common::lock();
        let (c, i) = (card(), usize::from(capture));
        if c.ino[i] != pages.meta.ino {
            return;
        }
        (c.holder[i], c.ino[i], c.linked, c.claimed[i]) = (0, 0, 0, 0);
    }
    super::midi::unclaim(capture);
}

/// Gives back to the other containers the substreams of programs that ended without closing
/// them.
pub fn release_abandoned() {
    for capture in [false, true] {
        let abandoned = {
            let _t = common::lock();
            let (c, i) = (card(), usize::from(capture));
            let gone = c.claimed[i] != 0 && holder(capture).is_none();
            if gone {
                c.claimed[i] = 0;
            }
            gone
        };
        if abandoned {
            super::midi::unclaim(capture);
        }
    }
}

pub fn linked() -> bool {
    let _t = common::lock();
    card().linked != 0
}

pub fn set_linked(on: bool) {
    let _t = common::lock();
    card().linked = on.into();
}

/// Records a descriptor of the sequencer or of raw MIDI.
pub fn opened(id: u32, node: &RamNode) {
    let _t = common::lock();
    if let Some(slot) = card().midi.iter_mut().find(|m| m[0] == 0) {
        *slot = [id.into(), node.number(), node.meta.ino];
    }
}

pub fn closed(id: u32) {
    let _t = common::lock();
    for slot in &mut card().midi {
        if slot[0] == u64::from(id) {
            *slot = [0; 3];
        }
    }
}

/// Takes from the record the descriptors that no live process holds.
pub fn abandoned() -> Vec<u32> {
    let _t = common::lock();
    let mut gone = Vec::new();
    for slot in &mut card().midi {
        if slot[0] != 0 && !RamNode::kept_open(slot[1], slot[2]) {
            gone.push(slot[0] as u32);
            *slot = [0; 3];
        }
    }
    gone
}

pub struct Held(&'static AtomicU64);

impl Drop for Held {
    fn drop(&mut self) {
        self.0.store(0, Ordering::Release);
    }
}

/// Locks the state of a stream against the other processes. The threads of this one take turns
/// before, on a lock of their own.
pub fn lock_stream(capture: bool) -> Held {
    let word = {
        let _t = common::lock();
        let at = &raw mut card().lock[usize::from(capture)];
        // SAFETY: an aligned word of the block, only ever accessed atomically.
        unsafe { AtomicU64::from_ptr(at) }
    };
    let me = u64::from(std::process::id());
    let mut tries = 0u32;
    loop {
        let Err(owner) = word.compare_exchange(0, me, Ordering::Acquire, Ordering::Relaxed) else {
            return Held(word);
        };
        tries += 1;
        // A process killed while it held the lock leaves it taken.
        if tries.is_multiple_of(64)
            && owner != me
            && !tree::pids().contains(&(owner as u32))
            && word
                .compare_exchange(owner, me, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
        {
            return Held(word);
        }
        std::thread::sleep(std::time::Duration::from_micros(200));
    }
}
