//! A HID joystick's usages as Linux's `hid-input` maps them to keys and axes, and as
//! `hid-playstation` does for Sony's pads.

use super::desc::{Axis, Desc, KEYS, Key};
use super::ff;

pub const DESKTOP: u16 = 1;
const SIMULATION: u16 = 2;
pub const BUTTON: u16 = 9;
pub const HAT: u16 = 0x39;
/// Application usages of the desktop page.
pub const JOYSTICK: u16 = 4;
pub const GAMEPAD: u16 = 5;
pub const MULTI_AXIS: u16 = 8;

const ABS_HAT0X: u16 = 0x10;
const BTN_MISC: u16 = 0x100;
const BTN_JOYSTICK: u16 = 0x120;
const BTN_GAMEPAD: u16 = 0x130;
const BTN_TRIGGER_HAPPY: u16 = 0x2c0;

/// Where the report value of a control goes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum To {
    /// Index in `Desc::keys`.
    Key(usize),
    /// Index in `Desc::axes`.
    Axis(usize),
    /// Index in `Desc::axes` of the x axis of a hat; y follows. The logical range of the hat.
    Hat(usize, i32, i32),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Control {
    pub page: u16,
    pub usage: u16,
}

/// What a device says it has.
pub struct Device {
    pub name: String,
    pub bus: u16,
    pub vendor: u16,
    pub product: u16,
    pub version: u16,
    pub application: u16,
    pub buttons: Vec<Control>,
    /// Each value with its logical range.
    pub values: Vec<(Control, i32, i32)>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sony {
    DualShock4,
    DualSense,
}

/// The Sony pads `hid-playstation` drives.
pub fn sony(vendor: u16, product: u16) -> Option<Sony> {
    match (vendor, product) {
        (0x054c, 0x05c4 | 0x09cc | 0x0ba0) => Some(Sony::DualShock4),
        (0x054c, 0x0ce6 | 0x0df2) => Some(Sony::DualSense),
        _ => None,
    }
}

/// The keys of the buttons 1 to 13 of a Sony pad: square, cross, circle, triangle, L1, R1, L2,
/// R2, create, options, L3, R3 and PS. The touchpad click is another device on Linux.
const SONY_KEYS: [u16; 13] = [
    0x134, 0x130, 0x131, 0x133, 0x136, 0x137, 0x138, 0x139, 0x13a, 0x13b, 0x13d, 0x13e, 0x13c,
];

fn button_key(application: u16, usage: u16) -> u16 {
    let n = usage - 1;
    match application {
        JOYSTICK if n <= 0xf => BTN_JOYSTICK + n,
        GAMEPAD if n <= 0xf => BTN_GAMEPAD + n,
        JOYSTICK | GAMEPAD => BTN_TRIGGER_HAPPY + (n - 0x10).min(0x27),
        _ => BTN_MISC + n.min(0x1f),
    }
}

/// The key of a button outside the button page: the D-pad, start and select of the desktop page.
fn desktop_key(usage: u16) -> Option<u16> {
    match usage {
        0x3d => Some(0x13b),
        0x3e => Some(0x13a),
        // Up, down, right, left: BTN_DPAD_UP, _DOWN, _RIGHT, _LEFT.
        0x90 => Some(0x220),
        0x91 => Some(0x221),
        0x92 => Some(0x223),
        0x93 => Some(0x222),
        _ => None,
    }
}

/// The `ABS_*` code of a value.
fn axis_code(c: Control) -> Option<u16> {
    match (c.page, c.usage) {
        // X, Y, Z, Rx, Ry, Rz, slider, dial, wheel.
        (DESKTOP, 0x30..=0x38) => Some(c.usage & 0xf),
        (SIMULATION, 0xba) => Some(7),
        (SIMULATION, 0xbb) => Some(6),
        (SIMULATION, 0xc4) => Some(9),
        (SIMULATION, 0xc5) => Some(10),
        (SIMULATION, 0xc8) => Some(8),
        _ => None,
    }
}

/// The control an axis comes from, and its logical range if it is a hat; none for a hat's y.
type From = Option<(Control, Option<(i32, i32)>)>;

/// The description of a device and where each of its controls goes.
pub fn map(d: &Device) -> (Desc, Vec<(Control, To)>) {
    let sony = sony(d.vendor, d.product);
    let mut keys: Vec<(Control, Key)> = Vec::new();
    for &c in &d.buttons {
        let code = match c.page {
            BUTTON if c.usage == 0 => None,
            BUTTON if sony.is_some() => SONY_KEYS.get(usize::from(c.usage - 1)).copied(),
            BUTTON => Some(button_key(d.application, c.usage)),
            DESKTOP => desktop_key(c.usage),
            _ => None,
        };
        let Some(mut code) = code else { continue };
        while keys.iter().any(|k| k.1.code == code) {
            code += 1;
        }
        let scan = if sony.is_some() {
            0
        } else {
            u32::from(c.page) << 16 | u32::from(c.usage)
        };
        if keys.len() < KEYS {
            keys.push((c, Key { code, scan }));
        }
    }
    // Each axis with where its value comes from; the y of a hat comes with its x.
    let mut axes: Vec<(Axis, From)> = Vec::new();
    let mut hats = 0;
    for &(c, min, max) in &d.values {
        if (c.page, c.usage) == (DESKTOP, HAT) {
            if hats < 4 {
                for side in 0..2 {
                    let axis = Axis {
                        code: ABS_HAT0X + 2 * hats + side,
                        min: -1,
                        max: 1,
                        fuzz: 0,
                        flat: 0,
                        res: 0,
                    };
                    axes.push((axis, (side == 0).then_some((c, Some((min, max))))));
                }
                hats += 1;
            }
            continue;
        }
        let Some(mut code) = axis_code(c) else {
            continue;
        };
        if sony.is_some() {
            // The right stick is Z and Rz, the triggers Rx and Ry.
            code = match c.usage {
                0x32 => 3,
                0x35 => 4,
                0x33 => 2,
                0x34 => 5,
                _ => code,
            };
        }
        while axes.iter().any(|a| a.0.code == code) {
            code += 1;
        }
        let range = i64::from(max) - i64::from(min);
        let (fuzz, flat) = match d.application {
            JOYSTICK | GAMEPAD if sony.is_none() => ((range >> 8) as i32, (range >> 4) as i32),
            _ => (0, 0),
        };
        let axis = Axis {
            code,
            min,
            max,
            fuzz,
            flat,
            res: 0,
        };
        if axes.len() < 64 {
            axes.push((axis, Some((c, None))));
        }
    }
    keys.sort_by_key(|k| k.1.code);
    axes.sort_by_key(|a| a.0.code);
    let mut to: Vec<(Control, To)> = keys
        .iter()
        .enumerate()
        .map(|(n, k)| (k.0, To::Key(n)))
        .collect();
    for (n, (_, from)) in axes.iter().enumerate() {
        match *from {
            Some((c, None)) => to.push((c, To::Axis(n))),
            Some((c, Some((min, max)))) => to.push((c, To::Hat(n, min, max))),
            None => {}
        }
    }
    let desc = Desc {
        name: d.name.clone(),
        bus: d.bus,
        vendor: d.vendor,
        product: d.product,
        // `hid-playstation` marks the devices it drives.
        version: if sony.is_some() {
            d.version | 0x8000
        } else {
            d.version
        },
        keys: keys.into_iter().map(|k| k.1).collect(),
        axes: axes.into_iter().map(|a| a.0).collect(),
        ff: if sony.is_some() { ff::MOTORS } else { 0 },
        effects: if sony.is_some() { ff::MOTOR_EFFECTS } else { 0 },
        ..Desc::default()
    };
    (desc, to)
}

/// Where a hat points, from its value in its logical range.
pub fn hat(value: i32, min: i32, max: i32) -> [i32; 2] {
    const WAYS: [[i32; 2]; 9] = [
        [0, 0],
        [0, -1],
        [1, -1],
        [1, 0],
        [1, 1],
        [0, 1],
        [-1, 1],
        [-1, 0],
        [-1, -1],
    ];
    if value < min || value > max {
        return WAYS[0];
    }
    let way = (i64::from(value) - i64::from(min)) * 8 / (i64::from(max) - i64::from(min) + 1) + 1;
    WAYS.get(way as usize).copied().unwrap_or(WAYS[0])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(vendor: u16, product: u16, application: u16, buttons: u16) -> Device {
        let value = |usage, min, max| {
            let control = Control {
                page: DESKTOP,
                usage,
            };
            (control, min, max)
        };
        Device {
            name: "stick".into(),
            bus: 3,
            vendor,
            product,
            version: 0x111,
            application,
            buttons: (1..=buttons)
                .map(|usage| Control {
                    page: BUTTON,
                    usage,
                })
                .collect(),
            values: vec![
                value(0x30, 0, 1023),
                value(0x31, 0, 1023),
                value(0x32, 0, 255),
                value(0x35, 0, 255),
                value(HAT, 0, 7),
            ],
        }
    }

    #[test]
    fn a_joystick_is_mapped_as_hid_input_does() {
        let (desc, to) = map(&device(0x1234, 1, JOYSTICK, 18));
        assert_eq!(desc.keys[0].code, 0x120);
        assert_eq!(desc.keys[15].code, 0x12f);
        assert_eq!(desc.keys[16].code, 0x2c0);
        let codes: Vec<u16> = desc.axes.iter().map(|a| a.code).collect();
        assert_eq!(codes, [0, 1, 2, 5, 16, 17]);
        assert_eq!((desc.axes[0].fuzz, desc.axes[0].flat), (3, 63));
        assert_eq!((desc.axes[4].min, desc.axes[4].fuzz), (-1, 0));
        assert!(to.iter().any(|t| t.1 == To::Hat(4, 0, 7)));
        assert_eq!(desc.ff, 0);
        assert_eq!(Desc::from_bytes(&desc.bytes()), Some(desc));
    }

    #[test]
    fn a_dualsense_is_mapped_as_hid_playstation_does() {
        let (desc, to) = map(&device(0x054c, 0x0ce6, GAMEPAD, 14));
        assert_eq!(desc.keys.len(), 13);
        // Cross is the first key, square is BTN_WEST.
        assert_eq!(desc.keys[0].code, 0x130);
        let square = Control {
            page: BUTTON,
            usage: 1,
        };
        assert!(to.contains(&(square, To::Key(3))));
        let codes: Vec<u16> = desc.axes.iter().map(|a| a.code).collect();
        assert_eq!(codes, [0, 1, 3, 4, 16, 17]);
        assert_eq!(desc.ff, ff::MOTORS);
    }

    #[test]
    fn a_hat_points_eight_ways() {
        assert_eq!(hat(0, 0, 7), [0, -1]);
        assert_eq!(hat(3, 0, 7), [1, 1]);
        assert_eq!(hat(8, 0, 7), [0, 0]);
        assert_eq!(hat(1, 1, 8), [0, -1]);
        assert_eq!(hat(2, 0, 3), [0, 1]);
    }
}
