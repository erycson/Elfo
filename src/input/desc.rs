//! What a controller is and what it holds, as `elfo.exe` tells it to the guest.

use super::{AXES, BTN_MODE, BUTTONS, Pad, ff};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Key {
    /// The evdev code.
    pub code: u16,
    /// The HID usage sent as `MSC_SCAN` before the key; 0 for none.
    pub scan: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Axis {
    /// The `ABS_*` code.
    pub code: u16,
    pub min: i32,
    pub max: i32,
    pub fuzz: i32,
    pub flat: i32,
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Desc {
    pub name: String,
    pub bus: u16,
    pub vendor: u16,
    pub product: u16,
    pub version: u16,
    /// Sorted by code, at most [`KEYS`].
    pub keys: Vec<Key>,
    /// Sorted by code.
    pub axes: Vec<Axis>,
    /// The `FF_*` codes it plays, a bit each.
    pub ff: u128,
    /// Force feedback effects it holds at once.
    pub effects: u8,
}

/// Keys a controller can have: one bit of [`State::keys`] each.
pub const KEYS: usize = 128;

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct State {
    /// Bit `n` is `Desc::keys[n]` held.
    pub keys: u128,
    /// The value of each of `Desc::axes`.
    pub axes: Vec<i32>,
}

impl State {
    pub fn held(&self, key: usize) -> bool {
        self.keys >> key & 1 != 0
    }

    pub fn bytes(&self) -> Vec<u8> {
        let mut out = self.keys.to_le_bytes().to_vec();
        self.axes.iter().for_each(|a| out.extend(a.to_le_bytes()));
        out
    }

    pub fn from_bytes(b: &[u8]) -> Option<State> {
        let (keys, axes) = b.split_first_chunk::<16>()?;
        Some(State {
            keys: u128::from_le_bytes(*keys),
            axes: axes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|a| i32::from_le_bytes(*a))
                .collect(),
        })
    }
}

/// Takes `n` bytes off the front.
fn take<'a>(b: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    let (head, tail) = b.split_at_checked(n)?;
    *b = tail;
    Some(head)
}

fn word(b: &mut &[u8]) -> Option<u16> {
    Some(u16::from_le_bytes(take(b, 2)?.try_into().ok()?))
}

fn long(b: &mut &[u8]) -> Option<i32> {
    Some(i32::from_le_bytes(take(b, 4)?.try_into().ok()?))
}

impl Desc {
    pub fn bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for v in [self.bus, self.vendor, self.product, self.version] {
            out.extend(v.to_le_bytes());
        }
        out.extend(self.ff.to_le_bytes());
        out.push(self.effects);
        let name = &self.name.as_bytes()[..self.name.len().min(255)];
        out.push(name.len() as u8);
        out.extend(name);
        out.push(self.keys.len() as u8);
        for k in &self.keys {
            out.extend(k.code.to_le_bytes());
            out.extend(k.scan.to_le_bytes());
        }
        out.push(self.axes.len() as u8);
        for a in &self.axes {
            out.extend(a.code.to_le_bytes());
            for v in [a.min, a.max, a.fuzz, a.flat] {
                out.extend(v.to_le_bytes());
            }
        }
        out
    }

    pub fn from_bytes(mut b: &[u8]) -> Option<Desc> {
        let b = &mut b;
        let [bus, vendor, product, version] = [word(b)?, word(b)?, word(b)?, word(b)?];
        let ff = u128::from_le_bytes(take(b, 16)?.try_into().ok()?);
        let effects = take(b, 1)?[0];
        let n = take(b, 1)?[0];
        let name = String::from_utf8_lossy(take(b, n.into())?).into_owned();
        let keys = (0..take(b, 1)?[0])
            .map(|_| {
                Some(Key {
                    code: word(b)?,
                    scan: long(b)? as u32,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        let axes = (0..take(b, 1)?[0])
            .map(|_| {
                Some(Axis {
                    code: word(b)?,
                    min: long(b)?,
                    max: long(b)?,
                    fuzz: long(b)?,
                    flat: long(b)?,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Desc {
            name,
            bus,
            vendor,
            product,
            version,
            keys,
            axes,
            ff,
            effects,
        })
    }

    /// The Xbox 360 pad every XInput controller is, as the `xpad` driver reports it.
    pub fn xbox() -> Desc {
        let mut keys: Vec<Key> = BUTTONS
            .iter()
            .map(|b| b.1)
            .chain([BTN_MODE])
            .map(|code| Key { code, scan: 0 })
            .collect();
        keys.sort_by_key(|k| k.code);
        Desc {
            name: "Microsoft X-Box 360 pad".into(),
            bus: 3,
            vendor: 0x045e,
            product: 0x028e,
            version: 0x0110,
            keys,
            axes: AXES
                .iter()
                .map(|&(code, min, max, fuzz, flat)| Axis {
                    code,
                    min,
                    max,
                    fuzz,
                    flat,
                })
                .collect(),
            ff: ff::MOTORS,
            effects: ff::MOTOR_EFFECTS,
        }
    }

    /// What an XInput controller holds, in the order of [`Desc::xbox`].
    pub fn xbox_state(&self, pad: &Pad) -> State {
        let mut keys = 0;
        for (n, key) in self.keys.iter().enumerate() {
            if BUTTONS
                .iter()
                .any(|b| b.1 == key.code && pad.buttons & b.0 != 0)
            {
                keys |= 1 << n;
            }
        }
        State {
            keys,
            axes: pad.axes().to_vec(),
        }
    }
}
