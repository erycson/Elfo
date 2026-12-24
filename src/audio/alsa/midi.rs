//! `/dev/snd/seq` and `/dev/snd/midiC0D0`: the descriptors of the sequencer and of the raw MIDI
//! device, served by the process that holds the sequencer (see [`crate::audio::midi`]).

use super::super::midi::{
    CLAIM, CLOSE, IOCTL, OPEN_RAW, OPEN_SEQ, POLL, PORTS, PROC, RAW_INFO, READ, UNCLAIM, WRITE,
};
use super::card;
use crate::ram::RamNode;
use crate::sys::errno::*;
use crate::{mem, signals, threads};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// The raw subdevice the control device was told to prefer (`u32::MAX`: any).
static PREFERRED: AtomicU32 = AtomicU32::new(u32::MAX);

/// A request to the sequencer: the result and the data of the reply.
fn ask(op: u8, id: u32, words: &[u32], bytes: &[u8]) -> (i64, Vec<u8>) {
    let mut m = vec![crate::audio::MIDI, op];
    for v in std::iter::once(&id).chain(words) {
        m.extend_from_slice(&v.to_le_bytes());
    }
    m.extend_from_slice(bytes);
    let Ok(mut reply) = crate::hostfs::audio(&m) else {
        return (-ENODEV, Vec::new());
    };
    if reply.len() < 5 || reply[0] != 1 {
        return (-ENODEV, Vec::new());
    }
    let result = i32::from_le_bytes([reply[1], reply[2], reply[3], reply[4]]);
    (result.into(), reply.split_off(5))
}

/// Takes the substream of a direction for this container; `false` when another has it.
pub fn claim(capture: bool) -> bool {
    ask(CLAIM, capture.into(), &[], &[]).0 != -EBUSY
}

pub fn unclaim(capture: bool) {
    ask(UNCLAIM, capture.into(), &[], &[]);
}

/// Whether Windows has MIDI devices: the card has a raw MIDI device when it does.
pub fn present() -> bool {
    static PRESENT: OnceLock<bool> = OnceLock::new();
    *PRESENT.get_or_init(|| {
        crate::hostfs::audio(&[crate::audio::MIDI, PORTS])
            .is_ok_and(|r| r.len() >= 5 && r[1..5] != [0; 4])
    })
}

/// The text of a file of `/proc/asound`: 0 the clients, 1 the raw device.
pub fn proc(which: u32) -> String {
    String::from_utf8_lossy(&ask(PROC, which, &[], &[]).1).into_owned()
}

pub fn prefer(subdevice: i32) {
    PREFERRED.store(subdevice as u32, Ordering::Release);
}

/// `RAWMIDI_INFO` of the control device, on the guest's structure.
pub fn info(arg: u64) -> i64 {
    // SAFETY: `struct snd_rawmidi_info`.
    let info = unsafe { mem::slice_mut(arg, 268) };
    let mut m = vec![crate::audio::MIDI, RAW_INFO];
    m.extend_from_slice(info);
    let Ok(reply) = crate::hostfs::audio(&m) else {
        return -ENODEV;
    };
    if reply.len() < 5 {
        return -ENODEV;
    }
    let result = i64::from(i32::from_le_bytes([reply[1], reply[2], reply[3], reply[4]]));
    if result == 0 && reply.len() >= 5 + info.len() {
        info.copy_from_slice(&reply[5..5 + info.len()]);
    }
    result
}

/// An open descriptor. Its number in the sequencer is in a file in RAM, which is how the
/// processes that share it, after `fork` or `SCM_RIGHTS`, are counted.
pub struct Midi {
    node: Arc<RamNode>,
    pub raw: bool,
}

impl Midi {
    fn new(raw: bool, id: u32) -> Result<Midi, i64> {
        let node = RamNode::new()?;
        let _ = node.write_at(0, &id.to_le_bytes());
        card::opened(id, &node);
        Ok(Midi { node, raw })
    }

    pub fn seq() -> Result<Midi, i64> {
        sweep();
        let (id, _) = ask(OPEN_SEQ, crate::tree::my(), &[], &[]);
        u32::try_from(id)
            .map_err(|_| id)
            .and_then(|id| Midi::new(false, id))
    }

    /// The raw device, to write (`directions` 1), to read (2) or both.
    pub fn raw(directions: u32, without_wait: bool) -> Result<Midi, i64> {
        sweep();
        loop {
            let preferred = PREFERRED.load(Ordering::Acquire);
            let pid = crate::sys::getpid() as u32;
            let (id, _) = ask(OPEN_RAW, directions, &[preferred, pid], &[]);
            if let Ok(id) = u32::try_from(id) {
                return Midi::new(true, id);
            }
            // A busy device is waited for.
            if id != -EAGAIN || without_wait {
                return Err(if id == -EAGAIN { -EBUSY } else { id });
            }
            pause()?;
        }
    }

    fn id(&self) -> u32 {
        let mut b = [0; 4];
        self.node.read_at(0, &mut b);
        u32::from_le_bytes(b)
    }

    pub fn export(&self) -> u64 {
        self.node.in_flight()
    }

    /// Before the descriptor goes to another container.
    pub fn send_away(&self, root: u32) {
        if self.node.migrate().is_ok() {
            self.node.deliver_to(root);
        }
    }

    pub fn import(raw: bool, no: u64) -> Midi {
        Midi {
            node: RamNode::receive(no),
            raw,
        }
    }

    pub fn ready(&self) -> (bool, bool) {
        let (bits, _) = ask(POLL, self.id(), &[], &[]);
        if bits < 0 {
            (true, true)
        } else {
            (bits & 1 != 0, bits & 2 != 0)
        }
    }

    pub fn read(&self, buf: &mut [u8], without_wait: bool) -> i64 {
        let max = buf.len().min(1 << 16) as u32;
        loop {
            let (r, data) = ask(READ, self.id(), &[max], &[]);
            if r >= 0 {
                let n = data.len().min(buf.len());
                buf[..n].copy_from_slice(&data[..n]);
                return n as i64;
            }
            if r != -EAGAIN || without_wait {
                return r;
            }
            if let Err(e) = pause() {
                return e;
            }
        }
    }

    pub fn write(&self, data: &[u8], without_wait: bool) -> i64 {
        let data = &data[..data.len().min(1 << 18)];
        let mut done = 0;
        loop {
            let (r, _) = ask(WRITE, self.id(), &[], &data[done..]);
            if r >= 0 {
                done += r as usize;
                if done >= data.len() || without_wait {
                    return done as i64;
                }
            } else if r != -EAGAIN || without_wait {
                return if done > 0 { done as i64 } else { r };
            }
            // The queue is full of scheduled events.
            if let Err(e) = pause() {
                return if done > 0 { done as i64 } else { e };
            }
        }
    }

    /// The ioctls, whose numbers say how long the argument is and which way it goes.
    pub fn ioctl(&self, request: u64, arg: u64) -> i64 {
        let size = (request >> 16 & 0x3fff) as usize;
        if arg == 0 {
            return -EFAULT;
        }
        // SAFETY: the guest's argument, of the size in the number of the command.
        let bytes = unsafe { mem::slice_mut(arg, size) };
        let (r, data) = ask(IOCTL, self.id(), &[(request & 0xff) as u32], bytes);
        // `_IOC_READ`: the guest reads what the kernel wrote.
        if r >= 0 && request >> 30 & 2 != 0 && data.len() == size {
            bytes.copy_from_slice(&data);
        }
        r
    }
}

impl Drop for Midi {
    fn drop(&mut self) {
        if self.node.alone() {
            let id = self.id();
            card::closed(id);
            ask(CLOSE, id, &[], &[]);
        }
    }
}

/// Closes the descriptors of processes that ended without closing them.
fn sweep() {
    for id in card::abandoned() {
        ask(CLOSE, id, &[], &[]);
    }
}

fn pause() -> Result<(), i64> {
    if signals::delivery() || threads::dying() {
        return Err(-ERESTART);
    }
    signals::sleep_or(Duration::from_millis(2), &[]);
    Ok(())
}
