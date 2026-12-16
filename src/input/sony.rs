//! The reports of Sony's pads as `hid-playstation` reads them: buttons and sticks, motion
//! sensors, touchpad and battery, and the reports that set their motors and lights.

use super::desc::{Axis, CONTACTS, Desc, Key, State};
use super::sysfs::{Battery, Led};
use super::usage::{self, Sony};

/// Units per g and per degree per second of the values the sensors report.
const ACC_PER_G: i32 = 8192;
const ACC_RANGE: i32 = 4 * ACC_PER_G;
const GYRO_PER_DEG_S: i32 = 1024;
const GYRO_RANGE: i32 = 2048 * GYRO_PER_DEG_S;

/// `INPUT_PROP_POINTER`, `_BUTTONPAD` and `_ACCELEROMETER`.
const PROP_POINTER: u8 = 1;
const PROP_BUTTONPAD: u8 = 1 << 2;
pub const PROP_ACCELEROMETER: u8 = 1 << 6;

/// The keys of the buttons in the order of the bits of [`Report::buttons`].
const KEYS: [u16; 13] = [
    0x134, 0x130, 0x131, 0x133, 0x136, 0x137, 0x138, 0x139, 0x13a, 0x13b, 0x13d, 0x13e, 0x13c,
];

/// The two sizes of the touchpad.
fn surface(kind: Sony) -> (i32, i32) {
    match kind {
        Sony::DualShock4 => (1920, 942),
        Sony::DualSense => (1920, 1080),
    }
}

/// The device of the motion sensors of the pad `of`.
pub fn motion_desc(of: &Desc) -> Desc {
    let axis = |code, range: i32, res| Axis {
        code,
        min: -range,
        max: range,
        fuzz: 16,
        flat: 0,
        res,
    };
    Desc {
        name: format!("{} Motion Sensors", of.name),
        keys: Vec::new(),
        axes: (0u16..6)
            .map(|code| match code {
                0..3 => axis(code, ACC_RANGE, ACC_PER_G),
                _ => axis(code, GYRO_RANGE, GYRO_PER_DEG_S),
            })
            .collect(),
        ff: 0,
        effects: 0,
        props: PROP_ACCELEROMETER,
        stamp: true,
        ..of.clone()
    }
}

/// The device of the touchpad of the pad `of`, a multitouch one with two slots.
pub fn touch_desc(of: &Desc, kind: Sony) -> Desc {
    let (width, height) = surface(kind);
    let axis = |code, max| Axis {
        code,
        min: 0,
        max,
        fuzz: 0,
        flat: 0,
        res: 0,
    };
    Desc {
        name: format!("{} Touchpad", of.name),
        // BTN_LEFT, BTN_TOOL_FINGER, BTN_TOUCH and BTN_TOOL_DOUBLETAP.
        keys: [0x110, 0x145, 0x14a, 0x14d]
            .map(|code| Key { code, scan: 0 })
            .to_vec(),
        // ABS_X, ABS_Y and the multitouch axes: slot, position and tracking id.
        axes: vec![
            axis(0, width - 1),
            axis(1, height - 1),
            axis(0x2f, CONTACTS as i32 - 1),
            axis(0x35, width - 1),
            axis(0x36, height - 1),
            axis(0x39, 0xffff),
        ],
        ff: 0,
        effects: 0,
        props: PROP_POINTER | PROP_BUTTONPAD,
        slots: CONTACTS as u8,
        ..of.clone()
    }
}

/// What the sensors of one pad are off by.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Calibration {
    /// Numerator and denominator of each gyroscope axis.
    gyro: [(i64, i64); 3],
    /// Bias, numerator and denominator of each accelerometer axis.
    accel: [(i64, i64, i64); 3],
}

impl Default for Calibration {
    /// The full scale of the sensors, for a pad that does not tell.
    fn default() -> Calibration {
        Calibration {
            gyro: [(GYRO_RANGE.into(), 32767); 3],
            accel: [(0, ACC_RANGE.into(), 32767); 3],
        }
    }
}

/// The calibration feature report: its id and size.
pub fn calibration_report(kind: Sony, bluetooth: bool) -> (u8, usize) {
    match (kind, bluetooth) {
        (Sony::DualSense, _) | (Sony::DualShock4, true) => (0x05, 41),
        (Sony::DualShock4, false) => (0x02, 37),
    }
}

/// The feature report that holds the address of the pad.
pub fn pairing_report(kind: Sony, bluetooth: bool) -> Option<(u8, usize)> {
    match (kind, bluetooth) {
        (Sony::DualSense, _) => Some((0x09, 20)),
        (Sony::DualShock4, false) => Some((0x12, 16)),
        (Sony::DualShock4, true) => None,
    }
}

/// An address as `%pMR` writes the bytes a pad reports.
pub fn address(bytes: &[u8]) -> String {
    let bytes: Vec<String> = bytes.iter().rev().map(|b| format!("{b:02x}")).collect();
    bytes.join(":")
}

fn word(data: &[u8], at: usize) -> i64 {
    data.get(at..at + 2)
        .map_or(0, |b| i16::from_le_bytes([b[0], b[1]]).into())
}

impl Calibration {
    pub fn parse(data: &[u8], kind: Sony, bluetooth: bool) -> Calibration {
        // A DualShock 4 on Bluetooth lists the three highs before the three lows.
        let ends = |n: usize| match (kind, bluetooth) {
            (Sony::DualShock4, true) => (7 + 2 * n, 13 + 2 * n),
            _ => (7 + 4 * n, 9 + 4 * n),
        };
        let speed = word(data, 19) + word(data, 21);
        let mut c = Calibration::default();
        for n in 0..3 {
            let (plus, minus) = ends(n);
            let bias = word(data, 1 + 2 * n);
            let denom = (word(data, plus) - bias).abs() + (word(data, minus) - bias).abs();
            if denom != 0 {
                c.gyro[n] = (speed * i64::from(GYRO_PER_DEG_S), denom);
            }
            let (plus, minus) = (word(data, 23 + 4 * n), word(data, 25 + 4 * n));
            let range = plus - minus;
            if range != 0 {
                c.accel[n] = (plus - range / 2, 2 * i64::from(ACC_PER_G), range);
            }
        }
        c
    }

    /// The values of the motion device, in the order of its axes.
    pub fn apply(&self, gyro: [i16; 3], accel: [i16; 3]) -> Vec<i32> {
        let accel = (0..3).map(|n| {
            let (bias, numer, denom) = self.accel[n];
            ((i64::from(accel[n]) - bias) * numer / denom) as i32
        });
        let gyro = (0..3).map(|n| {
            let (numer, denom) = self.gyro[n];
            (i64::from(gyro[n]) * numer / denom) as i32
        });
        accel.chain(gyro).collect()
    }
}

/// The time of the sensor reports, in microseconds, from the counter of the pad.
#[derive(Default)]
pub struct Clock {
    previous: Option<u32>,
    us: u32,
}

impl Clock {
    pub fn advance(&mut self, kind: Sony, ticks: u32) -> u32 {
        // A DualSense counts thirds of a microsecond in 32 bits, a DualShock 4 16/3 in 16.
        let (scale, mask) = match kind {
            Sony::DualSense => (1u64, u32::MAX),
            Sony::DualShock4 => (16, 0xffff),
        };
        let delta = match self.previous.replace(ticks) {
            Some(before) => ticks.wrapping_sub(before) & mask,
            None => ticks,
        };
        let us = (u64::from(delta) * scale + 1) / 3;
        self.us = self.us.wrapping_add(us as u32);
        self.us
    }
}

/// A full input report.
#[derive(PartialEq, Eq, Debug)]
pub struct Report {
    /// Square, cross, circle, triangle, L1, R1, L2, R2, create, options, L3, R3 and PS.
    buttons: u16,
    /// The eight ways clockwise from up, or 8.
    hat: u8,
    /// Left stick, right stick and the two triggers.
    sticks: [u8; 6],
    pub gyro: [i16; 3],
    pub accel: [i16; 3],
    pub ticks: u32,
    /// The fingers of each touch frame.
    pub touches: Vec<[Option<(i32, i32)>; CONTACTS]>,
    pub click: bool,
    /// The microphone button of a DualSense, which is no key: the driver mutes with it.
    pub mute: bool,
    pub battery: Battery,
}

fn point(p: &[u8]) -> Option<(i32, i32)> {
    let [contact, low, middle, high] = [p[0], p[1], p[2], p[3]].map(i32::from);
    (contact & 0x80 == 0).then_some(((middle & 0x0f) << 8 | low, high << 4 | middle >> 4))
}

/// The battery as each pad's status byte says it.
fn battery(kind: Sony, status: u8) -> Battery {
    let level = status & 0x0f;
    let percent = (level * 10 + 5).min(100);
    let (status, capacity) = match kind {
        Sony::DualSense => match status >> 4 {
            0 => ("Discharging", percent),
            1 => ("Charging", percent),
            2 => ("Full", 100),
            0xa | 0xb => ("Not charging", 0),
            _ => ("Unknown", 0),
        },
        // Bit 4 is the cable.
        Sony::DualShock4 if status & 0x10 != 0 => match level {
            0..=10 => ("Charging", percent),
            11 => ("Full", 100),
            _ => ("Unknown", 0),
        },
        Sony::DualShock4 => ("Discharging", percent),
    };
    Battery {
        status,
        capacity: Some(capacity),
        level: None,
    }
}

impl Report {
    /// `data` from its report id; `None` for reports of another kind, as the short ones of
    /// Bluetooth before the full mode.
    pub fn parse(data: &[u8], kind: Sony, bluetooth: bool) -> Option<Report> {
        let start = match (kind, bluetooth, *data.first()?) {
            (_, false, 0x01) => 1,
            (Sony::DualShock4, true, 0x11) => 3,
            (Sony::DualSense, true, 0x31) => 2,
            _ => return None,
        };
        let d = data.get(start..start + 61)?;
        let word = |at: usize| i16::from_le_bytes([d[at], d[at + 1]]);
        let three = |at: usize| [word(at), word(at + 2), word(at + 4)];
        let frame = |at: usize| [point(&d[at..]), point(&d[at + 4..])];
        let (held, triggers, ticks, gyro, status, touches) = match kind {
            Sony::DualSense => (
                &d[7..10],
                4,
                u32::from_le_bytes([d[27], d[28], d[29], d[30]]),
                15,
                d[52],
                vec![frame(32)],
            ),
            Sony::DualShock4 => {
                // Each touch report is a time and two points.
                let most = if bluetooth { 4 } else { 3 };
                let count = usize::from(d[32]).min(most);
                let frames = (0..count)
                    .filter(|n| 34 + 9 * n + 8 <= d.len())
                    .map(|n| frame(34 + 9 * n))
                    .collect();
                let ticks = u16::from_le_bytes([d[9], d[10]]).into();
                (&d[4..7], 7, ticks, 12, d[29], frames)
            }
        };
        let buttons =
            u16::from(held[0] >> 4) | u16::from(held[1]) << 4 | u16::from(held[2] & 1) << 12;
        Some(Report {
            buttons,
            hat: held[0] & 0x0f,
            sticks: [d[0], d[1], d[2], d[3], d[triggers], d[triggers + 1]],
            gyro: three(gyro),
            accel: three(gyro + 6),
            ticks,
            touches,
            click: held[2] & 2 != 0,
            mute: kind == Sony::DualSense && held[2] & 4 != 0,
            battery: battery(kind, status),
        })
    }

    /// What the gamepad device holds.
    pub fn pad(&self, desc: &Desc) -> State {
        let mut keys = 0;
        for (n, key) in desc.keys.iter().enumerate() {
            let bit = KEYS.iter().position(|&code| code == key.code);
            if bit.is_some_and(|bit| self.buttons >> bit & 1 != 0) {
                keys |= 1 << n;
            }
        }
        let [x, y, rx, ry, l2, r2] = self.sticks.map(i32::from);
        let [hat_x, hat_y] = usage::hat(self.hat.into(), 0, 7);
        let axes = desc
            .axes
            .iter()
            .map(|a| match a.code {
                0 => x,
                1 => y,
                2 => l2,
                3 => rx,
                4 => ry,
                5 => r2,
                0x10 => hat_x,
                0x11 => hat_y,
                _ => (a.min + a.max) / 2,
            })
            .collect();
        State {
            keys,
            axes,
            ..State::default()
        }
    }
}

/// The lights of a pad, as its LEDs in sysfs say.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lights {
    /// The five player LEDs, a bit each, and the lightbar.
    DualSense {
        players: u8,
        intensity: [u8; 3],
        brightness: u8,
    },
    DualShock4 {
        color: [u8; 3],
        on: bool,
    },
}

impl Lights {
    /// What the driver sets up for the pad it numbered `player`.
    pub fn new(kind: Sony, player: u32) -> Lights {
        match kind {
            Sony::DualSense => Lights::DualSense {
                players: [0b00100, 0b01010, 0b10101, 0b11011, 0b11111][player as usize % 5],
                intensity: [0; 3],
                brightness: 255,
            },
            Sony::DualShock4 => Lights::DualShock4 {
                color: [[0, 0, 0x40], [0x40, 0, 0], [0, 0x40, 0], [0x20, 0, 0x20]]
                    [player as usize % 4],
                on: true,
            },
        }
    }

    /// The LEDs of the input device `input`.
    pub fn leds(&self, input: &str) -> Vec<Led> {
        let led = |name: &str, brightness, max| Led {
            name: format!("{input}:{name}"),
            brightness,
            max,
            multi: None,
        };
        match *self {
            Lights::DualSense {
                players,
                intensity,
                brightness,
            } => {
                let mut leds: Vec<Led> = (0..5)
                    .map(|n| led(&format!("white:player-{}", n + 1), players >> n & 1, 1))
                    .collect();
                leds.push(Led {
                    multi: Some(intensity),
                    ..led("rgb:indicator", brightness, 255)
                });
                leds
            }
            Lights::DualShock4 {
                color: [r, g, b],
                on,
            } => vec![
                led("red", r, 255),
                led("green", g, 255),
                led("blue", b, 255),
                led("global", on.into(), 1),
            ],
        }
    }

    /// Writes `file` of the LED `name` (after the input device's name).
    pub fn set(&mut self, name: &str, file: &str, values: &[u8]) -> bool {
        let Some(&value) = values.first() else {
            return false;
        };
        match self {
            Lights::DualSense {
                players,
                intensity,
                brightness,
            } => match (name, file) {
                ("rgb:indicator", "brightness") => *brightness = value,
                ("rgb:indicator", "multi_intensity") => match values.try_into() {
                    Ok(colors) => *intensity = colors,
                    Err(_) => return false,
                },
                (_, "brightness") => {
                    let Some(n) = name
                        .strip_prefix("white:player-")
                        .and_then(|n| n.parse::<u8>().ok())
                        .filter(|n| (1..=5).contains(n))
                    else {
                        return false;
                    };
                    *players = *players & !(1 << (n - 1)) | u8::from(value > 0) << (n - 1);
                }
                _ => return false,
            },
            Lights::DualShock4 { color, on } => match (name, file) {
                ("red", "brightness") => color[0] = value,
                ("green", "brightness") => color[1] = value,
                ("blue", "brightness") => color[2] = value,
                ("global", "brightness") => *on = value > 0,
                _ => return false,
            },
        }
        true
    }

    /// The output report that shows the lights.
    pub fn report(&self, bluetooth: bool, sequence: u8) -> Vec<u8> {
        match *self {
            Lights::DualSense {
                players,
                intensity,
                brightness,
            } => {
                // The color of a multicolor LED is its intensities scaled by its brightness.
                let color = intensity.map(|c| (u16::from(c) * u16::from(brightness) / 255) as u8);
                let mut common = [0u8; 47];
                // Lightbar and player indicator; the lightbar setup releases the firmware's.
                common[1] = 0x04 | 0x10;
                common[38] = 0x02;
                common[41] = 0x02;
                common[43] = players;
                common[44..47].copy_from_slice(&color);
                output(Sony::DualSense, bluetooth, sequence, &common)
            }
            Lights::DualShock4 { color, on } => {
                let mut common = [0u8; 10];
                common[0] = 0x02;
                if on {
                    common[5..8].copy_from_slice(&color);
                }
                output(Sony::DualShock4, bluetooth, sequence, &common)
            }
        }
    }
}

/// The CRC-32 Sony's pads close a Bluetooth report with, the transaction header included.
fn crc32(data: &[u8]) -> u32 {
    !std::iter::once(&0xa2)
        .chain(data)
        .fold(!0u32, |mut crc, &b| {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = crc >> 1 ^ 0xedb8_8320 & (crc & 1).wrapping_neg();
            }
            crc
        })
}

/// An output report that carries `common`, the part both transports share.
fn output(kind: Sony, bluetooth: bool, sequence: u8, common: &[u8]) -> Vec<u8> {
    let (length, head): (usize, &[u8]) = match (kind, bluetooth) {
        (Sony::DualShock4, false) => (32, &[0x05]),
        (Sony::DualShock4, true) => (78, &[0x11, 0xc0, 0]),
        (Sony::DualSense, false) => (48, &[0x02]),
        (Sony::DualSense, true) => (78, &[0x31, 0, 0x10]),
    };
    let mut report = vec![0; length];
    report[..head.len()].copy_from_slice(head);
    report[head.len()..head.len() + common.len()].copy_from_slice(common);
    if bluetooth {
        if kind == Sony::DualSense {
            report[1] = sequence << 4;
        }
        let crc = crc32(&report[..length - 4]).to_le_bytes();
        report[length - 4..].copy_from_slice(&crc);
    }
    report
}

/// The output report that mutes the microphone of a DualSense, or not, and lights the button.
pub fn microphone(bluetooth: bool, sequence: u8, muted: bool) -> Vec<u8> {
    let mut common = [0u8; 10];
    // The LED of the button and the power save that holds the microphone.
    common[1] = 0x01 | 0x02;
    common[8] = muted.into();
    common[9] = u8::from(muted) << 4;
    output(Sony::DualSense, bluetooth, sequence, &common)
}

/// The output report that sets the motors.
pub fn rumble(kind: Sony, bluetooth: bool, sequence: u8, strong: u8, weak: u8) -> Vec<u8> {
    let common: &[u8] = match kind {
        Sony::DualShock4 => &[0x01, 0, 0, weak, strong],
        Sony::DualSense => &[0x03, 0, weak, strong],
    };
    output(kind, bluetooth, sequence, common)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rumble_reports_end_as_the_pad_expects() {
        let report = rumble(Sony::DualSense, true, 2, 200, 100);
        assert_eq!(report.len(), 78);
        assert_eq!(&report[..7], [0x31, 0x20, 0x10, 0x03, 0, 100, 200]);
        assert_eq!(report[74..], crc32(&report[..74]).to_le_bytes());
        let usb = rumble(Sony::DualShock4, false, 0, 200, 100);
        assert_eq!(&usb[..6], [0x05, 0x01, 0, 0, 100, 200]);
    }

    /// A USB report of a DualSense: cross and PS held, the hat down, one finger and a click.
    fn dualsense() -> Vec<u8> {
        let mut r = vec![0u8; 64];
        r[0] = 0x01;
        r[1..7].copy_from_slice(&[10, 20, 30, 40, 50, 60]);
        r[8..11].copy_from_slice(&[0x24, 0, 0x03]);
        for (n, v) in [100i16, -200, 300, 0, 8192, -100].into_iter().enumerate() {
            r[16 + 2 * n..18 + 2 * n].copy_from_slice(&v.to_le_bytes());
        }
        r[28..32].copy_from_slice(&3000u32.to_le_bytes());
        // Finger 0 at (0x123, 0x456), finger 1 not there.
        r[33..37].copy_from_slice(&[5, 0x23, 0x61, 0x45]);
        r[37] = 0x80;
        r[53] = 0x17;
        r
    }

    #[test]
    fn a_dualsense_report_is_read() {
        let r = Report::parse(&dualsense(), Sony::DualSense, false).unwrap();
        assert_eq!((r.buttons, r.hat), (0b1_0000_0000_0010, 4));
        assert_eq!(r.sticks, [10, 20, 30, 40, 50, 60]);
        assert_eq!(r.gyro, [100, -200, 300]);
        assert_eq!(r.accel, [0, 8192, -100]);
        assert_eq!(r.touches, [[Some((0x123, 0x456)), None]]);
        assert!(r.click && !r.mute);
        let muted = microphone(false, 0, true);
        assert_eq!((muted[2], muted[9], muted[10]), (0x03, 1, 0x10));
        assert_eq!(
            (r.battery.status, r.battery.capacity),
            ("Charging", Some(75))
        );
        assert_eq!(Clock::default().advance(Sony::DualSense, r.ticks), 1000);
        // The same from Bluetooth, one byte later.
        let mut bt = vec![0x31, 0];
        bt.extend(&dualsense()[1..]);
        assert_eq!(Report::parse(&bt, Sony::DualSense, true), Some(r));
        assert_eq!(
            Report::parse(&dualsense()[..10], Sony::DualSense, true),
            None
        );
    }

    #[test]
    fn a_dualshock4_report_is_read() {
        let mut r = vec![0u8; 64];
        r[0] = 0x01;
        r[5..8].copy_from_slice(&[0x18, 0x01, 0]);
        r[8] = 255;
        r[10..12].copy_from_slice(&3u16.to_le_bytes());
        r[13..15].copy_from_slice(&7i16.to_le_bytes());
        r[30] = 0x1b;
        // Two touch frames of two points each.
        r[33] = 2;
        r[35..39].copy_from_slice(&[1, 2, 0x30, 4]);
        r[39] = 0x80;
        r[44] = 0x80;
        r[48] = 0x80;
        let r = Report::parse(&r, Sony::DualShock4, false).unwrap();
        assert_eq!((r.buttons, r.hat, r.sticks[4]), (0b1_0001, 8, 255));
        assert_eq!(r.gyro, [7, 0, 0]);
        assert_eq!(r.touches, [[Some((2, 0x43)), None], [None, None]]);
        assert_eq!(r.battery.status, "Full");
        let mut clock = Clock::default();
        assert_eq!(clock.advance(Sony::DualShock4, r.ticks), 16);
        // The counter of 16 bits wraps.
        assert_eq!(clock.advance(Sony::DualShock4, 0), 16 + 349_509);
    }

    #[test]
    fn the_calibration_scales_the_sensors() {
        let mut data = vec![0u8; 41];
        let mut put = |at: usize, v: i16| data[at..at + 2].copy_from_slice(&v.to_le_bytes());
        for n in 0..3 {
            put(7 + 4 * n, 1024);
            put(9 + 4 * n, -1024);
            put(23 + 4 * n, 8292);
            put(25 + 4 * n, -8092);
        }
        put(19, 1);
        put(21, 1);
        let c = Calibration::parse(&data, Sony::DualSense, false);
        assert_eq!(
            c.apply([5, -6, 7], [100, 8292, -8092]),
            [0, 8192, -8192, 5, -6, 7]
        );
        // A pad that answers nothing keeps the full scale.
        let c = Calibration::parse(&[0; 41], Sony::DualSense, false);
        assert_eq!(c, Calibration::default());
    }

    #[test]
    fn the_leds_of_a_pad_are_set() {
        let mut lights = Lights::new(Sony::DualSense, 0);
        let names: Vec<String> = lights.leds("input0").into_iter().map(|l| l.name).collect();
        assert_eq!(names[2], "input0:white:player-3");
        assert_eq!(names[5], "input0:rgb:indicator");
        assert!(lights.set("white:player-1", "brightness", &[1]));
        assert!(lights.set("rgb:indicator", "multi_intensity", &[200, 100, 0]));
        assert!(lights.set("rgb:indicator", "brightness", &[51]));
        assert!(!lights.set("white:player-9", "brightness", &[1]));
        let report = lights.report(false, 0);
        assert_eq!((report.len(), report[0], report[2]), (48, 0x02, 0x14));
        assert_eq!(report[44..48], [0b101, 40, 20, 0]);
        let mut lights = Lights::new(Sony::DualShock4, 1);
        assert_eq!(
            lights.report(false, 0)[1..9],
            [0x02, 0, 0, 0, 0, 0x40, 0, 0]
        );
        assert!(lights.set("global", "brightness", &[0]));
        assert_eq!(lights.report(true, 0)[8..11], [0, 0, 0]);
    }
}
