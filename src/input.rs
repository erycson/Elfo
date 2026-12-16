//! Game controllers: Windows' XInput seen as Linux evdev devices (`/dev/input/event*`), each an
//! Xbox 360 pad as the `xpad` driver reports it. An open device is the read end of a pipe the
//! parent `elfo.exe` writes `input_event` records to, so read, poll and epoll need nothing more.

pub mod host;

use std::collections::BTreeMap;
use std::sync::Mutex;

use crate::files;
use crate::sys::errno::{EACCES, EFAULT, EINVAL, ENODEV, ENOTTY};

/// Requests to the parent; each is the code followed by 32-bit words.
const COUNT: u8 = 1;
const OPEN: u8 = 2;
const STATE: u8 = 3;
const CLOCK: u8 = 4;
const RUMBLE: u8 = 5;

pub const EV_SYN: u16 = 0;
pub const EV_KEY: u16 = 1;
pub const EV_ABS: u16 = 3;
const EV_FF: u16 = 0x15;
const FF_RUMBLE: u16 = 0x50;
/// Effects a program can upload.
const EFFECTS: i32 = 16;

/// XInput button bit and the evdev key it is.
pub const BUTTONS: [(u16, u16); 10] = [
    (0x1000, 0x130), // A: BTN_SOUTH
    (0x2000, 0x131), // B: BTN_EAST
    (0x4000, 0x133), // X: BTN_X
    (0x8000, 0x134), // Y: BTN_Y
    (0x0100, 0x136), // left shoulder
    (0x0200, 0x137), // right shoulder
    (0x0020, 0x13a), // back: BTN_SELECT
    (0x0010, 0x13b), // start
    (0x0040, 0x13d), // left thumb
    (0x0080, 0x13e), // right thumb
];
/// BTN_MODE: the guide button, which XInput does not report but every pad has.
const BTN_MODE: u16 = 0x13c;

/// ABS_X, ABS_Y, ABS_Z, ABS_RX, ABS_RY, ABS_RZ, ABS_HAT0X, ABS_HAT0Y with (min, max, fuzz, flat).
pub const AXES: [(u16, i32, i32, i32, i32); 8] = [
    (0x00, -32768, 32767, 16, 128),
    (0x01, -32768, 32767, 16, 128),
    (0x02, 0, 255, 0, 0),
    (0x03, -32768, 32767, 16, 128),
    (0x04, -32768, 32767, 16, 128),
    (0x05, 0, 255, 0, 0),
    (0x10, -1, 1, 0, 0),
    (0x11, -1, 1, 0, 0),
];

/// XINPUT_GAMEPAD.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
#[repr(C)]
pub struct Pad {
    pub buttons: u16,
    pub triggers: [u8; 2],
    /// Left x and y, right x and y; up is positive.
    pub sticks: [i16; 4],
}

impl Pad {
    /// The value of each of [`AXES`]; in evdev, down is positive.
    pub fn axes(&self) -> [i32; 8] {
        let [lx, ly, rx, ry] = self.sticks.map(i32::from);
        let hat = |less: u16, more: u16| {
            i32::from(self.buttons & more != 0) - i32::from(self.buttons & less != 0)
        };
        [
            lx,
            -1 - ly,
            i32::from(self.triggers[0]),
            rx,
            -1 - ry,
            i32::from(self.triggers[1]),
            hat(0x0004, 0x0008),
            hat(0x0001, 0x0002),
        ]
    }

    pub fn bytes(&self) -> [u8; 12] {
        let mut b = [0; 12];
        b[..2].copy_from_slice(&self.buttons.to_le_bytes());
        b[2..4].copy_from_slice(&self.triggers);
        for (to, v) in b[4..].as_chunks_mut::<2>().0.iter_mut().zip(self.sticks) {
            to.copy_from_slice(&v.to_le_bytes());
        }
        b
    }

    fn from_bytes(b: &[u8]) -> Option<Pad> {
        let b: &[u8; 12] = b.try_into().ok()?;
        let word = |k: usize| [b[k], b[k + 1]];
        Some(Pad {
            buttons: u16::from_le_bytes(word(0)),
            triggers: [b[2], b[3]],
            sticks: [4, 6, 8, 10].map(|k| i16::from_le_bytes(word(k))),
        })
    }
}

/// The inode of an open device: the mark, the controller and a number of its own.
const MARK: u64 = 0xe7;

pub fn slot_of(ino: u64) -> Option<u32> {
    (ino >> 56 == MARK).then_some(((ino >> 52) & 0xf) as u32)
}

fn ino_of(slot: u32) -> u64 {
    MARK << 56 | u64::from(slot) << 52 | (files::pipe::new_ino() & ((1 << 52) - 1))
}

fn call(code: u8, words: &[u32]) -> Result<Vec<u8>, i64> {
    let mut m = vec![code];
    words.iter().for_each(|w| m.extend(w.to_le_bytes()));
    crate::hostfs::input(&m).map_err(|_| -ENODEV)
}

/// How many devices the container has: zero without `--device /dev/input`.
pub fn count() -> u32 {
    crate::limits::get("input")
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}

/// Asked once, when the container starts: a device for each controller plugged in, and one
/// for a controller plugged in later.
pub fn plugged() -> u32 {
    call(COUNT, &[])
        .ok()
        .and_then(|r| Some(u32::from_le_bytes(r.try_into().ok()?)))
        .unwrap_or(1)
}

/// The number of `/dev/input/eventN`, if the container has that device.
pub fn device(guest: &str) -> Option<u32> {
    let n: u32 = guest.strip_prefix("/dev/input/event")?.parse().ok()?;
    (n < count()).then_some(n)
}

/// open(2) of a device.
pub fn open(slot: u32, flags: u64) -> i64 {
    let ino = ino_of(slot);
    let reply = match call(OPEN, &[slot, ino as u32, (ino >> 32) as u32]) {
        Ok(r) => r,
        Err(e) => return e,
    };
    match <[u8; 8]>::try_from(reply.as_slice()) {
        Ok(h) => files::pipe::device(u64::from_le_bytes(h) as usize, ino, flags),
        Err(_) => -EACCES,
    }
}

/// Uploaded rumble effects: (inode, id) to (strong, weak, milliseconds).
static UPLOADED: Mutex<BTreeMap<(u64, i16), [u32; 3]>> = Mutex::new(BTreeMap::new());

/// write(2) to a device: `EV_FF` plays and stops the uploaded effects.
pub fn write(ino: u64, data: &[u8]) -> i64 {
    let Some(slot) = slot_of(ino) else {
        return -EINVAL;
    };
    if !data.len().is_multiple_of(24) {
        return -EINVAL;
    }
    for e in data.as_chunks::<24>().0 {
        let kind = u16::from_le_bytes([e[16], e[17]]);
        let code = u16::from_le_bytes([e[18], e[19]]) as i16;
        let value = i32::from_le_bytes([e[20], e[21], e[22], e[23]]);
        if kind != EV_FF {
            continue;
        }
        let found = UPLOADED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(ino, code))
            .copied();
        if let Some([strong, weak, ms]) = found {
            let words = if value > 0 {
                [slot, strong, weak, ms]
            } else {
                [slot, 0, 0, 0]
            };
            if let Err(e) = call(RUMBLE, &words) {
                return e;
            }
        }
    }
    data.len() as i64
}

/// Sets bit `n` of a little-endian bit array.
fn bit(bits: &mut [u8], n: u16) {
    if let Some(b) = bits.get_mut(usize::from(n / 8)) {
        *b |= 1 << (n % 8);
    }
}

fn state(slot: u32) -> Result<Pad, i64> {
    let reply = call(STATE, &[slot])?;
    Pad::from_bytes(&reply).ok_or(-ENODEV)
}

/// The evdev ioctls (type `E`) of an open device; `None` for other descriptors and requests.
pub fn ioctl(fd: u64, request: u64, arg: u64) -> Option<i64> {
    if (request >> 8) & 0xff != u64::from(b'E') {
        return None;
    }
    let ino = files::pipe_ino(fd)?;
    let slot = slot_of(ino)?;
    Some(evdev(ino, slot, request, arg).unwrap_or_else(|e| e))
}

fn evdev(ino: u64, slot: u32, request: u64, arg: u64) -> Result<i64, i64> {
    let nr = (request & 0xff) as u16;
    let size = ((request >> 16) & 0x3fff) as usize;
    // EVIOCGRAB and EVIOCRMFF pass a number, the others a pointer.
    match nr {
        0x90 => return Ok(0),
        0x81 => {
            UPLOADED
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&(ino, arg as i16));
            return Ok(0);
        }
        _ => {}
    }
    if arg == 0 {
        return Err(-EFAULT);
    }
    // SAFETY: the guest's buffer of the size the request carries.
    let out = unsafe { std::slice::from_raw_parts_mut(arg as *mut u8, size) };
    // Answers of variable length are cut to the buffer and return how much was written.
    let mut answer = |bytes: &[u8]| {
        let n = bytes.len().min(out.len());
        out[..n].copy_from_slice(&bytes[..n]);
        n as i64
    };
    let mut bits = [0u8; 96];
    match nr {
        // EVIOCGVERSION
        0x01 => answer(&0x0001_0001u32.to_le_bytes()),
        // EVIOCGID: USB, Microsoft, Xbox 360 pad.
        0x02 => answer(
            &[3u16, 0x045e, 0x028e, 0x0110]
                .map(u16::to_le_bytes)
                .concat(),
        ),
        0x06 => return Ok(answer(b"Microsoft X-Box 360 pad\0")),
        0x07 => return Ok(answer(format!("elfo/input{slot}\0").as_bytes())),
        0x08 => return Ok(answer(b"\0")),
        // EVIOCGPROP, and the LEDs, sounds and switches, which it has none of.
        0x09 | 0x19 | 0x1a | 0x1b => return Ok(answer(&bits[..size.min(8)])),
        // EVIOCGKEY: what is held now.
        0x18 => {
            let pad = state(slot)?;
            for (button, key) in BUTTONS {
                if pad.buttons & button != 0 {
                    bit(&mut bits, key);
                }
            }
            return Ok(answer(&bits));
        }
        // EVIOCGBIT(type): what it can report.
        0x20..=0x3f => {
            match nr - 0x20 {
                0 => [EV_SYN, EV_KEY, EV_ABS, EV_FF]
                    .into_iter()
                    .for_each(|t| bit(&mut bits, t)),
                EV_KEY => BUTTONS
                    .iter()
                    .map(|b| b.1)
                    .chain([BTN_MODE])
                    .for_each(|k| bit(&mut bits, k)),
                EV_ABS => AXES.iter().for_each(|a| bit(&mut bits, a.0)),
                EV_FF => bit(&mut bits, FF_RUMBLE),
                _ => {}
            }
            return Ok(answer(&bits));
        }
        // EVIOCGABS(axis): input_absinfo.
        0x40..=0x7f => {
            let i = AXES.iter().position(|a| a.0 == nr - 0x40).ok_or(-EINVAL)?;
            let (_, min, max, fuzz, flat) = AXES[i];
            let value = state(slot)?.axes()[i];
            answer(
                &[value, min, max, fuzz, flat, 0]
                    .map(i32::to_le_bytes)
                    .concat(),
            )
        }
        // EVIOCSFF: ff_effect, of which only rumble exists here.
        0x80 => {
            if size < 20 {
                return Err(-EINVAL);
            }
            let word = |k: usize| u16::from_le_bytes([out[k], out[k + 1]]);
            if word(0) != FF_RUMBLE {
                return Err(-EINVAL);
            }
            let effect = [word(16), word(18), word(10)].map(u32::from);
            let mut all = UPLOADED.lock().unwrap_or_else(|e| e.into_inner());
            let mut id = word(2) as i16;
            if id < 0 {
                id = (0..EFFECTS as i16)
                    .find(|&i| !all.contains_key(&(ino, i)))
                    .ok_or(-crate::sys::errno::ENOSPC)?;
                out[2..4].copy_from_slice(&id.to_le_bytes());
            }
            all.insert((ino, id), effect);
            0
        }
        // EVIOCGEFFECTS
        0x84 => answer(&EFFECTS.to_le_bytes()),
        // EVIOCSCLOCKID: the clock of the events.
        0xa0 => {
            let clock = u32::from_le_bytes([out[0], out[1], out[2], out[3]]);
            call(CLOCK, &[ino as u32, (ino >> 32) as u32, clock])?;
            0
        }
        _ => return Err(-ENOTTY),
    };
    Ok(0)
}
