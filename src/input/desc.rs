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
    /// Units per g, degree per second or millimetre; 0 for unknown.
    pub res: i32,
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
    /// The unique id `EVIOCGUNIQ` answers: the address of a controller.
    pub uniq: String,
    /// The `INPUT_PROP_*` bits.
    pub props: u8,
    /// Each report carries `MSC_TIMESTAMP`.
    pub stamp: bool,
    /// Multitouch slots, 0 for a device that is not a touchpad.
    pub slots: u8,
}

/// Keys a controller can have: one bit of [`State::keys`] each.
pub const KEYS: usize = 128;

/// Multitouch slots a touchpad can have.
pub const CONTACTS: usize = 2;

/// One multitouch slot: the finger in it, or -1, and where it was last.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Contact {
    pub id: i32,
    pub x: i32,
    pub y: i32,
}

impl Default for Contact {
    fn default() -> Contact {
        Contact { id: -1, x: 0, y: 0 }
    }
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct State {
    /// Bit `n` is `Desc::keys[n]` held.
    pub keys: u128,
    /// The value of each of `Desc::axes`.
    pub axes: Vec<i32>,
    /// `MSC_TIMESTAMP` of a motion sensor, in microseconds.
    pub stamp: u32,
    /// The multitouch slot the last events were about.
    pub slot: u8,
    pub contacts: [Contact; CONTACTS],
}

impl State {
    pub fn held(&self, key: usize) -> bool {
        self.keys >> key & 1 != 0
    }

    pub fn bytes(&self) -> Vec<u8> {
        let mut out = self.keys.to_le_bytes().to_vec();
        out.extend(self.stamp.to_le_bytes());
        out.push(self.slot);
        for c in &self.contacts {
            out.extend([c.id, c.x, c.y].map(i32::to_le_bytes).concat());
        }
        self.axes.iter().for_each(|a| out.extend(a.to_le_bytes()));
        out
    }

    pub fn from_bytes(mut b: &[u8]) -> Option<State> {
        let b = &mut b;
        let keys = u128::from_le_bytes(take(b, 16)?.try_into().ok()?);
        let stamp = long(b)? as u32;
        let slot = take(b, 1)?[0];
        let mut contacts = [Contact::default(); CONTACTS];
        for c in &mut contacts {
            *c = Contact {
                id: long(b)?,
                x: long(b)?,
                y: long(b)?,
            };
        }
        Some(State {
            keys,
            stamp,
            slot,
            contacts,
            axes: b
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

fn text(b: &mut &[u8]) -> Option<String> {
    let n = take(b, 1)?[0];
    Some(String::from_utf8_lossy(take(b, n.into())?).into_owned())
}

impl Desc {
    pub fn bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for v in [self.bus, self.vendor, self.product, self.version] {
            out.extend(v.to_le_bytes());
        }
        out.extend(self.ff.to_le_bytes());
        out.extend([self.effects, self.props, self.stamp.into(), self.slots]);
        for text in [&self.name, &self.uniq] {
            let text = &text.as_bytes()[..text.len().min(255)];
            out.push(text.len() as u8);
            out.extend(text);
        }
        out.push(self.keys.len() as u8);
        for k in &self.keys {
            out.extend(k.code.to_le_bytes());
            out.extend(k.scan.to_le_bytes());
        }
        out.push(self.axes.len() as u8);
        for a in &self.axes {
            out.extend(a.code.to_le_bytes());
            for v in [a.min, a.max, a.fuzz, a.flat, a.res] {
                out.extend(v.to_le_bytes());
            }
        }
        out
    }

    pub fn from_bytes(mut b: &[u8]) -> Option<Desc> {
        let b = &mut b;
        let [bus, vendor, product, version] = [word(b)?, word(b)?, word(b)?, word(b)?];
        let ff = u128::from_le_bytes(take(b, 16)?.try_into().ok()?);
        let [effects, props, stamp, slots] = take(b, 4)?.try_into().ok()?;
        let [name, uniq] = [text(b)?, text(b)?];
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
                    res: long(b)?,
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
            uniq,
            props,
            stamp: stamp != 0,
            slots,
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
                    res: 0,
                })
                .collect(),
            ff: ff::MOTORS,
            effects: ff::MOTOR_EFFECTS,
            ..Desc::default()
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
            ..State::default()
        }
    }
}
