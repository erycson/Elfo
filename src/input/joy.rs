//! The joydev interface (`/dev/input/js*`): `struct js_event` records, with the correction and
//! the maps a program may change (`JSIOC*`). The parent holds them and applies them to the
//! events; the guest asks it for them.

use super::{AXES, BTN_MODE, BUTTONS, JOY, Pad};
use crate::sys::errno::{EFAULT, EINVAL, ENODEV, ENOTTY};

const EVENT_BUTTON: u8 = 1;
const EVENT_AXIS: u8 = 2;
const EVENT_INIT: u8 = 0x80;
/// Buttons in the order of their codes, as joydev numbers them.
const CODES: usize = BUTTONS.len() + 1;
/// `ABS_CNT` and `KEY_MAX - BTN_MISC + 1`, the sizes of the maps.
const AXMAP: usize = 64;
const BTNMAP: usize = 512;
/// `struct js_corr`: eight coefficients, the precision and the type.
const CORR: usize = 36;

/// What is asked of the parent, after the inode.
const GET: u8 = 0;
const SET_CORR: u8 = 1;
const SET_AXMAP: u8 = 2;
const SET_BTNMAP: u8 = 3;

/// The buttons of the pad by code, with the XInput bit of each (none for the guide).
fn button_codes() -> [(u16, u16); CODES] {
    let mut all = [(0, BTN_MODE); CODES];
    for (to, from) in all.iter_mut().zip(BUTTONS) {
        *to = from;
    }
    all.sort_by_key(|b| b.1);
    all
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Correction {
    coefficients: [i32; 8],
    precision: i16,
    kind: u16,
}

impl Correction {
    /// What joydev sets up from the ranges of the axis.
    fn of((_, min, max, fuzz, flat): (u16, i32, i32, i32, i32)) -> Correction {
        let middle = (max + min) / 2;
        let half = (max - min) / 2 - 2 * flat;
        let gain = if half != 0 { (1 << 29) / half } else { 0 };
        Correction {
            coefficients: [middle - flat, middle + flat, gain, gain, 0, 0, 0, 0],
            precision: fuzz as i16,
            kind: 1,
        }
    }

    fn apply(&self, value: i32) -> i16 {
        let c = self.coefficients.map(i64::from);
        let value = i64::from(value);
        let corrected = match self.kind {
            // JS_CORR_BROKEN
            1 if value > c[0] && value < c[1] => 0,
            1 if value > c[0] => (c[3] * (value - c[1])) >> 14,
            1 => (c[2] * (value - c[0])) >> 14,
            _ => value,
        };
        corrected.clamp(-32767, 32767) as i16
    }

    fn bytes(&self) -> [u8; CORR] {
        let mut b = [0; CORR];
        for (to, v) in b.as_chunks_mut::<4>().0.iter_mut().zip(self.coefficients) {
            *to = v.to_le_bytes();
        }
        b[32..34].copy_from_slice(&self.precision.to_le_bytes());
        b[34..].copy_from_slice(&self.kind.to_le_bytes());
        b
    }

    fn from_bytes(b: &[u8]) -> Correction {
        let word = |k: usize| i32::from_le_bytes([b[k], b[k + 1], b[k + 2], b[k + 3]]);
        Correction {
            coefficients: std::array::from_fn(|i| word(i * 4)),
            precision: i16::from_le_bytes([b[32], b[33]]),
            kind: u16::from_le_bytes([b[34], b[35]]),
        }
    }
}

/// The state of one open joystick device, in the parent.
pub struct Joystick {
    correction: [Correction; AXES.len()],
    /// The `ABS_*` code of each axis number.
    axes: [u8; AXMAP],
    /// The key code of each button number.
    buttons: [u16; BTNMAP],
}

impl Default for Joystick {
    fn default() -> Joystick {
        let mut axes = [0; AXMAP];
        for (to, a) in axes.iter_mut().zip(AXES) {
            *to = a.0 as u8;
        }
        let mut buttons = [0; BTNMAP];
        for (to, b) in buttons.iter_mut().zip(button_codes()) {
            *to = b.1;
        }
        Joystick {
            correction: AXES.map(Correction::of),
            axes,
            buttons,
        }
    }
}

fn event(out: &mut Vec<u8>, value: i16, kind: u8, number: usize) {
    let ms = crate::sys::clock(1).unwrap_or_default().as_millis() as u32;
    out.extend(ms.to_le_bytes());
    out.extend(value.to_le_bytes());
    out.push(kind);
    out.push(number as u8);
}

impl Joystick {
    /// The value of the button or axis with each number.
    fn values(&self, pad: &Pad) -> ([i16; CODES], [i16; AXES.len()]) {
        let codes = button_codes();
        let buttons = std::array::from_fn(|n| {
            let held = codes
                .iter()
                .any(|b| b.1 == self.buttons[n] && pad.buttons & b.0 != 0);
            i16::from(held)
        });
        let values = pad.axes();
        let axes = std::array::from_fn(|n| {
            AXES.iter()
                .position(|a| a.0 == u16::from(self.axes[n]))
                .map_or(0, |i| self.correction[i].apply(values[i]))
        });
        (buttons, axes)
    }

    fn events(&self, from: Option<&Pad>, to: &Pad) -> Vec<u8> {
        let init = if from.is_none() { EVENT_INIT } else { 0 };
        let before = from.map(|p| self.values(p));
        let (buttons, axes) = self.values(to);
        let mut out = Vec::new();
        for (n, &v) in buttons.iter().enumerate() {
            if before.is_none_or(|b| b.0[n] != v) {
                event(&mut out, v, EVENT_BUTTON | init, n);
            }
        }
        for (n, &v) in axes.iter().enumerate() {
            if before.is_none_or(|b| b.1[n] != v) {
                event(&mut out, v, EVENT_AXIS | init, n);
            }
        }
        out
    }

    /// The events a device begins with.
    pub fn initial(&self, pad: &Pad) -> Vec<u8> {
        self.events(None, pad)
    }

    pub fn changes(&self, from: &Pad, to: &Pad) -> Vec<u8> {
        self.events(Some(from), to)
    }

    /// Reads or changes the correction and the maps, asked by the guest's ioctl.
    pub fn command(&mut self, data: &[u8]) -> Option<Vec<u8>> {
        let (&op, data) = data.split_first()?;
        match op {
            GET => {
                let mut out = Vec::new();
                self.correction.iter().for_each(|c| out.extend(c.bytes()));
                out.extend(self.axes);
                self.buttons
                    .iter()
                    .for_each(|b| out.extend(b.to_le_bytes()));
                return Some(out);
            }
            SET_CORR => {
                for (to, from) in self.correction.iter_mut().zip(data.as_chunks::<CORR>().0) {
                    *to = Correction::from_bytes(from);
                }
            }
            SET_AXMAP => {
                let n = data.len().min(AXMAP);
                self.axes[..n].copy_from_slice(&data[..n]);
            }
            SET_BTNMAP => {
                for (to, from) in self.buttons.iter_mut().zip(data.as_chunks::<2>().0) {
                    *to = u16::from_le_bytes(*from);
                }
            }
            _ => return None,
        }
        Some(Vec::new())
    }
}

fn ask(ino: u64, op: u8, data: &[u8]) -> Result<Vec<u8>, i64> {
    let mut m = vec![JOY];
    m.extend((ino as u32).to_le_bytes());
    m.extend(((ino >> 32) as u32).to_le_bytes());
    m.push(op);
    m.extend_from_slice(data);
    crate::hostfs::input(&m).map_err(|_| -ENODEV)
}

/// The `JSIOC*` ioctls.
pub fn ioctl(ino: u64, request: u64, arg: u64) -> Result<i64, i64> {
    let nr = request & 0xff;
    let size = ((request >> 16) & 0x3fff) as usize;
    if arg == 0 {
        return Err(-EFAULT);
    }
    // SAFETY: the guest's buffer of the size the request carries.
    let out = unsafe { std::slice::from_raw_parts_mut(arg as *mut u8, size) };
    let answer = |out: &mut [u8], bytes: &[u8]| {
        let n = bytes.len().min(out.len());
        out[..n].copy_from_slice(&bytes[..n]);
    };
    let corrections = AXES.len() * CORR;
    match nr {
        // JSIOCGVERSION
        0x01 => answer(out, &0x0002_0100u32.to_le_bytes()),
        // JSIOCGAXES, JSIOCGBUTTONS
        0x11 => answer(out, &[AXES.len() as u8]),
        0x12 => answer(out, &[CODES as u8]),
        // JSIOCGNAME
        0x13 => {
            let name = b"Microsoft X-Box 360 pad\0";
            answer(out, name);
            return Ok(name.len().min(size) as i64);
        }
        // JSIOCSCORR: the size of the request is that of one correction.
        0x21 => {
            // SAFETY: the guest's array, one correction per axis.
            let all = unsafe { std::slice::from_raw_parts(arg as *const u8, corrections) };
            ask(ino, SET_CORR, all)?;
        }
        // JSIOCGCORR
        0x22 => {
            let all = ask(ino, GET, &[])?;
            // SAFETY: the guest's array, one correction per axis.
            let to = unsafe { std::slice::from_raw_parts_mut(arg as *mut u8, corrections) };
            answer(to, &all[..corrections]);
        }
        // JSIOCSAXMAP, JSIOCSBTNMAP
        0x31 => {
            ask(ino, SET_AXMAP, out)?;
        }
        0x33 => {
            ask(ino, SET_BTNMAP, out)?;
        }
        // JSIOCGAXMAP, JSIOCGBTNMAP
        0x32 => answer(out, &ask(ino, GET, &[])?[corrections..][..AXMAP]),
        0x34 => answer(out, &ask(ino, GET, &[])?[corrections + AXMAP..]),
        _ => return Err(if size == 0 { -EINVAL } else { -ENOTTY }),
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_corrected_as_joydev_does() {
        let joy = Joystick::default();
        let pad = Pad {
            buttons: 0x1000,
            triggers: [0, 255],
            sticks: [1000, -32768, 0, 0],
        };
        let (buttons, axes) = joy.values(&pad);
        assert_eq!(buttons[0], 1);
        // Stick: past the flat part; triggers: from end to end; down is positive.
        assert_eq!(axes[0], 878);
        assert_eq!(axes[1], 32767);
        assert_eq!(axes[2], -32767);
        assert_eq!(axes[5], 32767);
    }
}
