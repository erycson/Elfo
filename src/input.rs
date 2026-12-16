//! Game controllers as Linux evdev (`/dev/input/event*`) and joydev (`/dev/input/js*`)
//! devices: an XInput controller is an Xbox 360 pad as the `xpad` driver reports it, any other
//! joystick is what `hid-input` makes of its HID reports. An open device is the read end of a pipe the parent `elfo.exe` writes the events to, so read, poll and
//! epoll need nothing more. A device is there while its controller is plugged in: the pipe is
//! closed when it is unplugged, and a hidden process of the tree tells inotify (`watch`).

mod desc;
mod hid;
pub mod host;
mod joy;
mod usage;

use std::collections::BTreeMap;
use std::sync::Mutex;

pub use desc::{Desc, State};

use crate::files;
use crate::files::inotify;
use crate::sys::errno::{EFAULT, EINVAL, ENODEV, ENOSPC, ENOSYS, ENOTTY};

/// Requests to the parent; each is the code followed by 32-bit words.
const PRESENT: u8 = 1;
const OPEN: u8 = 2;
const STATE: u8 = 3;
const CLOCK: u8 = 4;
const RUMBLE: u8 = 5;
/// The correction and maps of a joystick device.
const JOY: u8 = 6;
/// What the controller of a slot is.
const DESC: u8 = 7;

/// Controllers there can be at once, as many as joydev numbers.
const SLOTS: u32 = 16;

pub const EV_SYN: u16 = 0;
pub const EV_KEY: u16 = 1;
pub const EV_ABS: u16 = 3;
const EV_MSC: u16 = 4;
const MSC_SCAN: u16 = 4;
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
}

/// The inode of an open device: the mark, the controller, the interface and a number of its own.
const MARK: u64 = 0xe7;
const JOYSTICK: u64 = 1 << 51;

/// One device node: the controller's number and the interface.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Node {
    pub slot: u32,
    pub joy: bool,
}

impl Node {
    pub fn name(self) -> String {
        let kind = if self.joy { "js" } else { "event" };
        format!("{kind}{}", self.slot)
    }

    /// Device numbers: joydev is 13:n, evdev 13:64+n.
    pub fn minor(self) -> u32 {
        if self.joy { self.slot } else { 64 + self.slot }
    }

    fn parse(name: &str) -> Option<Node> {
        let (joy, n) = match name.strip_prefix("js") {
            Some(n) => (true, n),
            None => (false, name.strip_prefix("event")?),
        };
        let slot: u32 = n.parse().ok().filter(|&s| s < SLOTS)?;
        (n == slot.to_string()).then_some(Node { slot, joy })
    }

    pub fn of_ino(ino: u64) -> Option<Node> {
        (ino >> 56 == MARK).then_some(Node {
            slot: ((ino >> 52) & 0xf) as u32,
            joy: ino & JOYSTICK != 0,
        })
    }

    fn ino(self) -> u64 {
        let joy = if self.joy { JOYSTICK } else { 0 };
        MARK << 56 | u64::from(self.slot) << 52 | joy | (files::pipe::new_ino() & (JOYSTICK - 1))
    }
}

fn call(code: u8, words: &[u32]) -> Result<Vec<u8>, i64> {
    let mut m = vec![code];
    words.iter().for_each(|w| m.extend(w.to_le_bytes()));
    crate::hostfs::input(&m).map_err(|_| -ENODEV)
}

/// Whether the container was given the controllers (`--device /dev/input`).
pub fn enabled() -> bool {
    crate::limits::get("input").is_some()
}

/// The controllers plugged in now, one bit each.
fn present() -> u32 {
    call(PRESENT, &[])
        .ok()
        .and_then(|r| Some(u32::from_le_bytes(r.try_into().ok()?)))
        .unwrap_or(0)
}

/// The device nodes there are now.
pub fn nodes() -> Vec<Node> {
    if !enabled() {
        return Vec::new();
    }
    let mask = present();
    (0..SLOTS)
        .filter(|s| mask & 1 << s != 0)
        .flat_map(|slot| [false, true].map(|joy| Node { slot, joy }))
        .collect()
}

/// The device at `/dev/input/...`, if the container has it now.
pub fn device(guest: &str) -> Option<Node> {
    let node = Node::parse(guest.strip_prefix("/dev/input/")?)?;
    (enabled() && present() & 1 << node.slot != 0).then_some(node)
}

/// Starts the hidden process that turns controllers plugged and unplugged into inotify events.
/// Called by the guest's first process before the program starts.
pub fn start() {
    if !enabled() || !crate::hostfs::remote() {
        return;
    }
    let mut process = std::ptr::null_mut();
    match crate::process::clone_hidden(&mut process) {
        0 => {
            crate::threads::register_main();
            watch()
        }
        pid if pid > 0 => {
            // SAFETY: the child's handle, which nobody waits on.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(process) };
        }
        _ => eprintln!("elfo: the controllers are not watched for plugging"),
    }
}

fn watch() -> ! {
    // The program's standard streams are not ours to keep open.
    if let Ok(null) = u64::try_from(files::open_at(files::ops::AT_FDCWD, "/dev/null", 2, 0)) {
        for fd in 0..3 {
            files::dup2(null, fd);
        }
    }
    let mut before = present();
    loop {
        std::thread::sleep(std::time::Duration::from_millis(250));
        let now = present();
        for slot in (0..SLOTS).filter(|s| (now ^ before) & 1 << s != 0) {
            for joy in [false, true] {
                let path = format!("/dev/input/{}", Node { slot, joy }.name());
                if now & 1 << slot != 0 {
                    inotify::event(inotify::IN_CREATE, &path, false);
                    // udev sets the permissions next, which programs wait for.
                    inotify::event(inotify::IN_ATTRIB, &path, false);
                } else {
                    inotify::deleted(&path, false);
                }
            }
        }
        before = now;
    }
}

/// open(2) of a device.
pub fn open(node: Node, flags: u64) -> i64 {
    let ino = node.ino();
    let words = [
        node.slot,
        ino as u32,
        (ino >> 32) as u32,
        u32::from(node.joy),
    ];
    let reply = match call(OPEN, &words) {
        Ok(r) => r,
        Err(e) => return e,
    };
    match <[u8; 8]>::try_from(reply.as_slice()) {
        Ok(h) => files::pipe::device(u64::from_le_bytes(h) as usize, ino, flags),
        Err(_) => -ENODEV,
    }
}

/// Uploaded rumble effects: (inode, id) to (strong, weak, milliseconds).
static UPLOADED: Mutex<BTreeMap<(u64, i16), [u32; 3]>> = Mutex::new(BTreeMap::new());

/// write(2) to a device: `EV_FF` plays and stops the uploaded effects.
pub fn write(ino: u64, data: &[u8]) -> i64 {
    let Some(Node { slot, joy: false }) = Node::of_ino(ino) else {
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

/// What the controller of a slot is.
pub fn desc(slot: u32) -> Result<Desc, i64> {
    Desc::from_bytes(&call(DESC, &[slot])?).ok_or(-ENODEV)
}

fn state(slot: u32) -> Result<State, i64> {
    State::from_bytes(&call(STATE, &[slot])?).ok_or(-ENODEV)
}

/// The ioctls of an open device, evdev (type `E`) or joydev (type `j`); `None` for other
/// descriptors and requests.
pub fn ioctl(fd: u64, request: u64, arg: u64) -> Option<i64> {
    let kind = (request >> 8) & 0xff;
    if kind != u64::from(b'E') && kind != u64::from(b'j') {
        return None;
    }
    let ino = files::pipe_ino(fd)?;
    let node = Node::of_ino(ino)?;
    if node.joy != (kind == u64::from(b'j')) {
        return Some(-ENOTTY);
    }
    // Unplugged, the parent has closed the other end.
    if files::pipe_broken(fd) {
        return Some(-ENODEV);
    }
    let answer = if node.joy {
        joy::ioctl(ino, request, arg)
    } else {
        evdev(ino, node.slot, request, arg)
    };
    Some(answer.unwrap_or_else(|e| e))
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
    let desc = desc(slot)?;
    let scans = desc.keys.iter().any(|k| k.scan != 0);
    let mut bits = [0u8; 96];
    match nr {
        // EVIOCGVERSION
        0x01 => answer(&0x0001_0001u32.to_le_bytes()),
        // EVIOCGID: bus, maker, product and version.
        0x02 => answer(
            &[desc.bus, desc.vendor, desc.product, desc.version]
                .map(u16::to_le_bytes)
                .concat(),
        ),
        0x06 => return Ok(answer(format!("{}\0", desc.name).as_bytes())),
        0x07 => return Ok(answer(format!("elfo/input{slot}\0").as_bytes())),
        0x08 => return Ok(answer(b"\0")),
        // EVIOCGPROP, and the LEDs, sounds and switches, which it has none of.
        0x09 | 0x19 | 0x1a | 0x1b => return Ok(answer(&bits[..size.min(8)])),
        // EVIOCGKEY: what is held now.
        0x18 => {
            let held = state(slot)?;
            for (n, key) in desc.keys.iter().enumerate() {
                if held.held(n) {
                    bit(&mut bits, key.code);
                }
            }
            return Ok(answer(&bits));
        }
        // EVIOCGBIT(type): what it can report.
        0x20..=0x3f => {
            match nr - 0x20 {
                0 => [
                    (EV_SYN, true),
                    (EV_KEY, !desc.keys.is_empty()),
                    (EV_ABS, !desc.axes.is_empty()),
                    (EV_MSC, scans),
                    (EV_FF, desc.rumble),
                ]
                .into_iter()
                .filter(|t| t.1)
                .for_each(|t| bit(&mut bits, t.0)),
                EV_KEY => desc.keys.iter().for_each(|k| bit(&mut bits, k.code)),
                EV_ABS => desc.axes.iter().for_each(|a| bit(&mut bits, a.code)),
                EV_MSC if scans => bit(&mut bits, MSC_SCAN),
                EV_FF if desc.rumble => bit(&mut bits, FF_RUMBLE),
                _ => {}
            }
            return Ok(answer(&bits));
        }
        // EVIOCGABS(axis): input_absinfo.
        0x40..=0x7f => {
            let i = desc
                .axes
                .iter()
                .position(|a| a.code == nr - 0x40)
                .ok_or(-EINVAL)?;
            let a = desc.axes[i];
            let value = state(slot)?.axes.get(i).copied().unwrap_or(0);
            answer(
                &[value, a.min, a.max, a.fuzz, a.flat, 0]
                    .map(i32::to_le_bytes)
                    .concat(),
            )
        }
        // EVIOCSFF: ff_effect, of which only rumble exists here.
        0x80 => {
            if !desc.rumble {
                return Err(-ENOSYS);
            }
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
                    .ok_or(-ENOSPC)?;
                out[2..4].copy_from_slice(&id.to_le_bytes());
            }
            all.insert((ino, id), effect);
            0
        }
        // EVIOCGEFFECTS
        0x84 => answer(&if desc.rumble { EFFECTS } else { 0 }.to_le_bytes()),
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
