//! Nintendo's Switch controllers as `hid-nintendo` drives them: their own reports, asked for
//! with subcommands, their keys and axes, and their HD rumble.

use std::time::Duration;

use super::desc::{Axis, Desc, Key, State};
use super::ff;

/// How long an answer of the controller is waited for.
const ANSWER: Duration = Duration::from_millis(250);
/// How often a subcommand is sent before it is given up.
const TRIES: u32 = 3;

const RUMBLE_AND_SUBCOMMAND: u8 = 0x01;
const RUMBLE_ONLY: u8 = 0x10;
const USB_COMMAND: u8 = 0x80;
const USB_REPLY: u8 = 0x81;
const SUBCOMMAND_REPLY: u8 = 0x21;
const FULL_REPORT: u8 = 0x30;

const DEVICE_INFO: u8 = 0x02;
const SET_REPORT_MODE: u8 = 0x03;
const SPI_READ: u8 = 0x10;
const PLAYER_LIGHTS: u8 = 0x30;
const ENABLE_VIBRATION: u8 = 0x48;

/// The controller, as it reads and is written to.
pub trait Link {
    fn send(&mut self, report: &[u8]) -> bool;
    /// The next input report; `Ok(None)` if none came in time, `Err` once unplugged.
    fn receive(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>, ()>;
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Pro,
    LeftJoyCon,
    RightJoyCon,
}

/// The controllers `hid-nintendo` drives that are handled here; `None` in the kind means the
/// controller says which it is (the charging grip).
pub fn known(vendor: u16, product: u16) -> Option<Option<Kind>> {
    match (vendor, product) {
        (0x057e, 0x2009) => Some(Some(Kind::Pro)),
        (0x057e, 0x2006) => Some(Some(Kind::LeftJoyCon)),
        (0x057e, 0x2007) => Some(Some(Kind::RightJoyCon)),
        (0x057e, 0x200e) => Some(None),
        _ => None,
    }
}

/// Bits of the three bytes of buttons of a report.
const Y: u32 = 0;
const X: u32 = 1;
const B: u32 = 2;
const A: u32 = 3;
const SR_RIGHT: u32 = 4;
const SL_RIGHT: u32 = 5;
const R: u32 = 6;
const ZR: u32 = 7;
const MINUS: u32 = 8;
const PLUS: u32 = 9;
const RIGHT_STICK: u32 = 10;
const LEFT_STICK: u32 = 11;
const HOME: u32 = 12;
const CAPTURE: u32 = 13;
const DOWN: u32 = 16;
const UP: u32 = 17;
const RIGHT: u32 = 18;
const LEFT: u32 = 19;
const SR_LEFT: u32 = 20;
const SL_LEFT: u32 = 21;
const L: u32 = 22;
const ZL: u32 = 23;

/// The evdev code and report bit of each button.
fn buttons(kind: Kind) -> &'static [(u16, u32)] {
    match kind {
        Kind::Pro => &[
            (0x130, B),
            (0x131, A),
            (0x133, X),
            (0x134, Y),
            (0x135, CAPTURE),
            (0x136, L),
            (0x137, R),
            (0x138, ZL),
            (0x139, ZR),
            (0x13a, MINUS),
            (0x13b, PLUS),
            (0x13c, HOME),
            (0x13d, LEFT_STICK),
            (0x13e, RIGHT_STICK),
        ],
        Kind::LeftJoyCon => &[
            (0x135, CAPTURE),
            (0x136, L),
            (0x137, SL_LEFT),
            (0x138, ZL),
            (0x139, SR_LEFT),
            (0x13a, MINUS),
            (0x13d, LEFT_STICK),
            (0x220, UP),
            (0x221, DOWN),
            (0x222, LEFT),
            (0x223, RIGHT),
        ],
        Kind::RightJoyCon => &[
            (0x130, B),
            (0x131, A),
            (0x133, X),
            (0x134, Y),
            (0x136, SL_RIGHT),
            (0x137, R),
            (0x138, SR_RIGHT),
            (0x139, ZR),
            (0x13b, PLUS),
            (0x13c, HOME),
            (0x13e, RIGHT_STICK),
        ],
    }
}

/// Raw center and ends of one axis of a stick.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Range {
    min: i32,
    center: i32,
    max: i32,
}

const DEFAULT_RANGE: Range = Range {
    min: 500,
    center: 2000,
    max: 3500,
};

/// `joycon_map_stick_val`.
fn mapped(raw: i32, r: Range) -> i32 {
    let value = if raw > r.center {
        (raw - r.center) * 32767 / (r.max - r.center)
    } else {
        (r.center - raw) * -32767 / (r.center - r.min)
    };
    value.clamp(-32767, 32767)
}

/// The two 12-bit numbers three bytes hold.
fn pair(b: &[u8]) -> [i32; 2] {
    [
        i32::from(b[0]) | i32::from(b[1] & 0x0f) << 8,
        i32::from(b[1] >> 4) | i32::from(b[2]) << 4,
    ]
}

/// The calibration of a stick as its flash holds it, the two sticks in different orders.
fn calibration(data: &[u8], left: bool) -> Option<[Range; 2]> {
    let data: &[u8; 9] = data.first_chunk()?;
    let [first, second, third] = [pair(&data[0..3]), pair(&data[3..6]), pair(&data[6..9])];
    let (above, center, below) = if left {
        (first, second, third)
    } else {
        (third, first, second)
    };
    let range = |n: usize| {
        let r = Range {
            min: center[n] - below[n],
            center: center[n],
            max: center[n] + above[n],
        };
        (r.min < r.center && r.center < r.max).then_some(r)
    };
    Some([range(0)?, range(1)?])
}

/// The frequencies sent are the driver's defaults, 320 and 160 Hz.
const HIGH_FREQUENCY: u16 = 0x0001;
const LOW_FREQUENCY: u8 = 0x40;

/// The amplitudes there are, in thousandths, as `joycon_rumble_amplitudes`; entry `n` is sent as
/// `2n` for the high band and `0x40 + n / 2`, its top bit the odd ones, for the low one.
const AMPLITUDES: [u16; 101] = [
    0, 10, 12, 14, 17, 20, 24, 28, 33, 40, 47, 56, 67, 80, 95, 112, 117, 123, 128, 134, 140, 146,
    152, 159, 166, 173, 181, 189, 198, 206, 215, 225, 230, 235, 240, 245, 251, 256, 262, 268, 273,
    279, 286, 292, 298, 305, 311, 318, 325, 332, 340, 347, 355, 362, 370, 378, 387, 395, 404, 413,
    422, 431, 440, 450, 460, 470, 480, 491, 501, 512, 524, 535, 547, 559, 571, 584, 596, 609, 623,
    636, 650, 665, 679, 694, 709, 725, 741, 757, 773, 790, 808, 825, 843, 862, 881, 900, 920, 940,
    960, 981, 1003,
];

/// The four bytes of one motor at a magnitude of 0 to 65535.
fn encode(magnitude: u16) -> [u8; 4] {
    let amplitude = u32::from(magnitude) * 1003 / 65535;
    let n = AMPLITUDES
        .iter()
        .position(|&a| u32::from(a) >= amplitude)
        .unwrap_or(AMPLITUDES.len() - 1) as u16;
    let high = 2 * n as u8;
    let low = 0x40 + n / 2 + if n % 2 == 1 { 0x8000 } else { 0 };
    [
        (HIGH_FREQUENCY >> 8) as u8,
        (HIGH_FREQUENCY as u8).wrapping_add(high),
        LOW_FREQUENCY + (low >> 8) as u8,
        low as u8,
    ]
}

/// The rumble bytes of a report: the strong motor is the left one.
pub fn rumble(strong: u16, weak: u16) -> [u8; 8] {
    let mut data = [0; 8];
    data[..4].copy_from_slice(&encode(strong));
    data[4..].copy_from_slice(&encode(weak));
    data
}

/// What the driver learnt of a controller, and the reports it sends it.
pub struct Controller {
    pub kind: Kind,
    bluetooth: bool,
    /// Left x and y, right x and y.
    sticks: [Range; 4],
    /// The length of the output reports.
    length: usize,
    packet: u8,
}

impl Controller {
    fn report(&self, head: &[u8]) -> Vec<u8> {
        let mut report = vec![0; self.length.max(head.len())];
        report[..head.len()].copy_from_slice(head);
        report
    }

    fn output(&mut self, id: u8, motors: [u8; 8], rest: &[u8]) -> Vec<u8> {
        let mut head = vec![id, self.packet];
        self.packet = (self.packet + 1) & 0xf;
        head.extend(motors);
        head.extend(rest);
        self.report(&head)
    }

    /// The report that only sets the motors.
    pub fn motors(&mut self, motors: [u8; 8]) -> Vec<u8> {
        self.output(RUMBLE_ONLY, motors, &[])
    }

    /// Reads reports until one `wanted`, for a while.
    fn answer(link: &mut impl Link, wanted: impl Fn(&[u8]) -> bool) -> Option<Vec<u8>> {
        // The controller streams its state meanwhile.
        for _ in 0..32 {
            let report = link.receive(ANSWER).ok()??;
            if wanted(&report) {
                return Some(report);
            }
        }
        None
    }

    fn usb(&self, link: &mut impl Link, command: u8, answered: bool) -> bool {
        if !link.send(&self.report(&[USB_COMMAND, command])) {
            return false;
        }
        !answered || Self::answer(link, |r| r.starts_with(&[USB_REPLY, command])).is_some()
    }

    /// The reply to a subcommand, from its report id.
    fn subcommand(&mut self, link: &mut impl Link, command: u8, data: &[u8]) -> Option<Vec<u8>> {
        let mut rest = vec![command];
        rest.extend(data);
        for _ in 0..TRIES {
            let report = self.output(RUMBLE_AND_SUBCOMMAND, rumble(0, 0), &rest);
            if !link.send(&report) {
                return None;
            }
            let reply = Self::answer(link, |r| {
                r.len() > 20
                    && r[0] == SUBCOMMAND_REPLY
                    && r[13] & 0x80 != 0
                    && r[14] == command
                    // A read of the flash answers with what was asked.
                    && (command != SPI_READ || r[15..20] == *data)
            });
            if reply.is_some() {
                return reply;
            }
        }
        None
    }

    fn flash(&mut self, link: &mut impl Link, at: u32, length: u8) -> Option<Vec<u8>> {
        let mut data = at.to_le_bytes().to_vec();
        data.push(length);
        let reply = self.subcommand(link, SPI_READ, &data)?;
        reply.get(20..20 + usize::from(length)).map(<[u8]>::to_vec)
    }

    /// The calibration of one stick: the user's if there is one, else the factory's.
    fn stick(&mut self, link: &mut impl Link, left: bool) -> [Range; 2] {
        let (magic, user, factory) = if left {
            (0x8010, 0x8012, 0x603d)
        } else {
            (0x801b, 0x801d, 0x6046)
        };
        let at = match self.flash(link, magic, 2) {
            Some(m) if m == [0xb2, 0xa1] => user,
            _ => factory,
        };
        self.flash(link, at, 9)
            .and_then(|d| calibration(&d, left))
            .unwrap_or([DEFAULT_RANGE; 2])
    }

    /// Takes the controller over, as the driver's probe does. A controller that does not answer
    /// keeps the default calibration.
    pub fn start(
        link: &mut impl Link,
        kind: Option<Kind>,
        bluetooth: bool,
        length: usize,
    ) -> Controller {
        let mut c = Controller {
            kind: kind.unwrap_or(Kind::Pro),
            bluetooth,
            sticks: [DEFAULT_RANGE; 4],
            length,
            packet: 0,
        };
        // Handshake, 3 Mbit, handshake again and no timeout.
        if !c.bluetooth && c.usb(link, 0x02, true) {
            c.usb(link, 0x03, true);
            c.usb(link, 0x02, true);
            c.usb(link, 0x04, false);
        }
        if let Some(info) = c.subcommand(link, DEVICE_INFO, &[]) {
            if kind.is_none() {
                c.kind = match info[17] {
                    1 => Kind::LeftJoyCon,
                    2 => Kind::RightJoyCon,
                    _ => Kind::Pro,
                };
            }
            let [x, y] = c.stick(link, true);
            let [rx, ry] = c.stick(link, false);
            c.sticks = [x, y, rx, ry];
            c.subcommand(link, SET_REPORT_MODE, &[FULL_REPORT]);
            c.subcommand(link, ENABLE_VIBRATION, &[1]);
            c.subcommand(link, PLAYER_LIGHTS, &[1]);
        }
        c
    }

    /// The device as the driver describes it.
    pub fn desc(&self, name: String, vendor: u16, product: u16, version: u16) -> Desc {
        let stick = |code| Axis {
            code,
            min: -32767,
            max: 32767,
            fuzz: 250,
            flat: 500,
        };
        let hat = |code| Axis {
            code,
            min: -1,
            max: 1,
            fuzz: 0,
            flat: 0,
        };
        let axes = match self.kind {
            Kind::Pro => vec![stick(0), stick(1), stick(3), stick(4), hat(0x10), hat(0x11)],
            Kind::LeftJoyCon => vec![stick(0), stick(1)],
            Kind::RightJoyCon => vec![stick(3), stick(4)],
        };
        Desc {
            name,
            bus: if self.bluetooth { 5 } else { 3 },
            vendor,
            product,
            version,
            keys: buttons(self.kind)
                .iter()
                .map(|&(code, _)| Key { code, scan: 0 })
                .collect(),
            axes,
            ff: ff::MOTORS,
            effects: ff::MOTOR_EFFECTS,
        }
    }

    /// What a report says the controller holds; `None` for reports without it.
    pub fn state(&self, report: &[u8]) -> Option<State> {
        if report.len() < 12 || !matches!(report[0], SUBCOMMAND_REPLY | FULL_REPORT | 0x31) {
            return None;
        }
        let held = u32::from_le_bytes([report[3], report[4], report[5], 0]);
        let mut keys = 0;
        for (n, &(_, bit)) in buttons(self.kind).iter().enumerate() {
            if held & 1 << bit != 0 {
                keys |= 1 << n;
            }
        }
        // Up is positive on the sticks and negative in evdev.
        let stick = |at: usize, ranges: &[Range]| {
            let [x, y] = pair(&report[at..at + 3]);
            [mapped(x, ranges[0]), -mapped(y, ranges[1])]
        };
        let [x, y] = stick(6, &self.sticks[0..2]);
        let [rx, ry] = stick(9, &self.sticks[2..4]);
        let way = |less: u32, more: u32| {
            i32::from(held & 1 << more != 0) - i32::from(held & 1 << less != 0)
        };
        let axes = match self.kind {
            Kind::Pro => vec![x, y, rx, ry, way(LEFT, RIGHT), way(UP, DOWN)],
            Kind::LeftJoyCon => vec![x, y],
            Kind::RightJoyCon => vec![rx, ry],
        };
        Some(State { keys, axes })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    /// A Pro Controller on USB with a user calibration of the left stick.
    #[derive(Default)]
    struct Fake {
        sent: Vec<Vec<u8>>,
        replies: VecDeque<Vec<u8>>,
    }

    fn packed(a: u16, b: u16) -> [u8; 3] {
        [a as u8, (a >> 8) as u8 | (b << 4) as u8, (b >> 4) as u8]
    }

    impl Link for Fake {
        fn send(&mut self, report: &[u8]) -> bool {
            self.sent.push(report.to_vec());
            match report[0] {
                USB_COMMAND if report[1] != 4 => {
                    self.replies.push_back(vec![USB_REPLY, report[1]]);
                }
                RUMBLE_AND_SUBCOMMAND => {
                    let command = report[10];
                    let mut reply = vec![0; 64];
                    reply[0] = SUBCOMMAND_REPLY;
                    reply[13] = 0x80;
                    reply[14] = command;
                    if command == DEVICE_INFO {
                        reply[17] = 3;
                    }
                    if command == SPI_READ {
                        reply[15..20].copy_from_slice(&report[11..16]);
                        let at = u16::from_le_bytes([report[11], report[12]]);
                        let data: Vec<u8> = match at {
                            0x8010 => vec![0xb2, 0xa1],
                            0x801b => vec![0xff, 0xff],
                            // Above, center and below of the left stick.
                            0x8012 => {
                                [packed(1000, 1000), packed(2100, 1900), packed(1100, 900)].concat()
                            }
                            // Nothing calibrated: the defaults stand.
                            _ => vec![0; 9],
                        };
                        reply[20..20 + data.len()].copy_from_slice(&data);
                    }
                    // A state report comes before the reply.
                    self.replies.push_back(vec![FULL_REPORT; 64]);
                    self.replies.push_back(reply);
                }
                _ => {}
            }
            true
        }

        fn receive(&mut self, _: Duration) -> Result<Option<Vec<u8>>, ()> {
            Ok(self.replies.pop_front())
        }
    }

    #[test]
    fn a_pro_controller_is_taken_over_and_read() {
        let mut fake = Fake::default();
        let mut c = Controller::start(&mut fake, Some(Kind::Pro), false, 64);
        let usb: Vec<u8> = fake
            .sent
            .iter()
            .filter(|r| r[0] == USB_COMMAND)
            .map(|r| r[1])
            .collect();
        assert_eq!(usb, [2, 3, 2, 4]);
        let commands: Vec<u8> = fake
            .sent
            .iter()
            .filter(|r| r[0] == RUMBLE_AND_SUBCOMMAND)
            .map(|r| r[10])
            .collect();
        assert_eq!(commands, [2, 0x10, 0x10, 0x10, 0x10, 3, 0x48, 0x30]);
        assert!(fake.sent.iter().all(|r| r.len() == 64));

        let desc = c.desc("Pro Controller".into(), 0x057e, 0x2009, 0x0111);
        let codes: Vec<u16> = desc.keys.iter().map(|k| k.code).collect();
        assert_eq!(
            codes,
            (0x130..=0x13e).filter(|&c| c != 0x132).collect::<Vec<_>>()
        );
        let axes: Vec<u16> = desc.axes.iter().map(|a| a.code).collect();
        assert_eq!(axes, [0, 1, 3, 4, 0x10, 0x11]);
        assert_eq!((desc.axes[0].fuzz, desc.axes[0].flat), (250, 500));

        // B and up are held, the left stick is right and up, the right one at rest.
        let mut report = vec![0; 64];
        report[0] = FULL_REPORT;
        report[3..6].copy_from_slice(&(1u32 << B | 1 << UP).to_le_bytes()[..3]);
        report[6..9].copy_from_slice(&packed(3100, 2900));
        report[9..12].copy_from_slice(&packed(2000, 2000));
        let state = c.state(&report).unwrap();
        assert_eq!(state.keys, 1);
        assert_eq!(state.axes, [32767, -32767, 0, 0, 0, -1]);
        assert_eq!(c.state(&[USB_REPLY; 64]), None);

        let motors = c.motors(rumble(0xffff, 0));
        assert_eq!(motors[0], RUMBLE_ONLY);
        assert_eq!(
            motors[2..10],
            [0x00, 0xc9, 0x40, 0x72, 0x00, 0x01, 0x40, 0x40]
        );
    }

    #[test]
    fn a_silent_controller_keeps_the_defaults() {
        struct Silent;
        impl Link for Silent {
            fn send(&mut self, _: &[u8]) -> bool {
                true
            }
            fn receive(&mut self, _: Duration) -> Result<Option<Vec<u8>>, ()> {
                Ok(None)
            }
        }
        let c = Controller::start(&mut Silent, None, true, 49);
        assert_eq!(c.kind, Kind::Pro);
        assert_eq!(c.sticks, [DEFAULT_RANGE; 4]);
    }

    #[test]
    fn a_joy_con_has_its_own_half() {
        let c = Controller {
            kind: Kind::LeftJoyCon,
            bluetooth: true,
            sticks: [DEFAULT_RANGE; 4],
            length: 49,
            packet: 0,
        };
        let desc = c.desc("Joy-Con (L)".into(), 0x057e, 0x2006, 1);
        assert_eq!(desc.axes.len(), 2);
        assert_eq!(desc.keys.len(), 11);
        assert_eq!(known(0x057e, 0x2006), Some(Some(Kind::LeftJoyCon)));
        assert_eq!(known(0x054c, 0x2006), None);
    }
}
