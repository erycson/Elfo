//! Linux force feedback: `struct ff_effect`, and what `ff-memless` makes of the effects of a
//! device that only has two motors.

use std::time::Duration;

pub const RUMBLE: u16 = 0x50;
pub const PERIODIC: u16 = 0x51;
pub const CONSTANT: u16 = 0x52;
pub const SPRING: u16 = 0x53;
pub const FRICTION: u16 = 0x54;
pub const DAMPER: u16 = 0x55;
pub const INERTIA: u16 = 0x56;
pub const RAMP: u16 = 0x57;
pub const SQUARE: u16 = 0x58;
pub const TRIANGLE: u16 = 0x59;
pub const SINE: u16 = 0x5a;
pub const SAW_UP: u16 = 0x5b;
pub const SAW_DOWN: u16 = 0x5c;
pub const GAIN: u16 = 0x60;
pub const AUTOCENTER: u16 = 0x61;

/// `sizeof(struct ff_effect)` on x86-64.
pub const SIZE: usize = 48;

/// The bit of a code in a capability set.
pub const fn bit(code: u16) -> u128 {
    1 << code
}

/// What `ff-memless` advertises for a pad with two motors.
pub const MOTORS: u128 =
    bit(RUMBLE) | bit(PERIODIC) | bit(SQUARE) | bit(TRIANGLE) | bit(SINE) | bit(GAIN);
/// Effects a pad with two motors holds.
pub const MOTOR_EFFECTS: u8 = 16;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Envelope {
    pub attack_length: u16,
    pub attack_level: u16,
    pub fade_length: u16,
    pub fade_level: u16,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Condition {
    pub right_saturation: u16,
    pub left_saturation: u16,
    pub right_coeff: i16,
    pub left_coeff: i16,
    pub deadband: u16,
    pub center: i16,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Force {
    Rumble {
        strong: u16,
        weak: u16,
    },
    Periodic {
        waveform: u16,
        period: u16,
        magnitude: i16,
        offset: i16,
        phase: u16,
        envelope: Envelope,
    },
    Constant {
        level: i16,
        envelope: Envelope,
    },
    Ramp {
        start: i16,
        end: i16,
        envelope: Envelope,
    },
    /// Spring, damper, inertia or friction, one condition for each of two axes.
    Condition([Condition; 2]),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Effect {
    /// `FF_RUMBLE` to `FF_RAMP`.
    pub kind: u16,
    pub id: i16,
    pub direction: u16,
    pub button: u16,
    pub interval: u16,
    /// Milliseconds; 0 for no end.
    pub length: u16,
    pub delay: u16,
    pub force: Force,
}

impl Effect {
    /// `None` for a type that does not exist.
    pub fn parse(b: &[u8; SIZE]) -> Option<Effect> {
        let word = |k: usize| u16::from_le_bytes([b[k], b[k + 1]]);
        let signed = |k: usize| word(k) as i16;
        let envelope = |k: usize| Envelope {
            attack_length: word(k),
            attack_level: word(k + 2),
            fade_length: word(k + 4),
            fade_level: word(k + 6),
        };
        let condition = |k: usize| Condition {
            right_saturation: word(k),
            left_saturation: word(k + 2),
            right_coeff: signed(k + 4),
            left_coeff: signed(k + 6),
            deadband: word(k + 8),
            center: signed(k + 10),
        };
        let kind = word(0);
        let force = match kind {
            RUMBLE => Force::Rumble {
                strong: word(16),
                weak: word(18),
            },
            PERIODIC => Force::Periodic {
                waveform: word(16),
                period: word(18),
                magnitude: signed(20),
                offset: signed(22),
                phase: word(24),
                envelope: envelope(26),
            },
            CONSTANT => Force::Constant {
                level: signed(16),
                envelope: envelope(18),
            },
            RAMP => Force::Ramp {
                start: signed(16),
                end: signed(18),
                envelope: envelope(20),
            },
            SPRING | FRICTION | DAMPER | INERTIA => {
                Force::Condition([condition(16), condition(28)])
            }
            _ => return None,
        };
        Some(Effect {
            kind,
            id: signed(2),
            direction: word(4),
            button: word(6),
            interval: word(8),
            length: word(10),
            delay: word(12),
            force,
        })
    }

    /// The effect as a device with these capabilities takes it, as the input core checks it: a
    /// rumble becomes a sine on a device that has periodic forces only. `None` if it cannot.
    pub fn accepted(mut self, bits: u128) -> Option<Effect> {
        let has = |code: u16| code < 128 && bits & bit(code) != 0;
        if !has(self.kind) {
            let Force::Rumble { strong, weak } = self.force else {
                return None;
            };
            if !has(PERIODIC) {
                return None;
            }
            let magnitude = (u32::from(weak) / 3 + u32::from(strong) / 6).min(0x7fff);
            self.kind = PERIODIC;
            self.force = Force::Periodic {
                waveform: SINE,
                period: 50,
                magnitude: magnitude as i16,
                offset: 0,
                phase: 0,
                envelope: Envelope::default(),
            };
        }
        match self.force {
            Force::Periodic { waveform, .. } if !has(waveform) => None,
            _ => Some(self),
        }
    }

    /// Whether an effect played `count` times, `time` ago, is over, not yet heard (`delay`), or
    /// heard for the time given.
    pub fn at(&self, count: u32, time: Duration) -> Phase {
        let time = time.as_millis();
        let (delay, length) = (u128::from(self.delay), u128::from(self.length));
        if length == 0 {
            return match time.checked_sub(delay) {
                Some(t) => Phase::On(t as u64),
                None => Phase::Waiting,
            };
        }
        let cycle = delay + length;
        if time >= cycle * u128::from(count) {
            return Phase::Over;
        }
        match (time % cycle).checked_sub(delay) {
            Some(t) => Phase::On(t as u64),
            None => Phase::Waiting,
        }
    }

    /// The level of each motor, strong and weak, `time` milliseconds into the effect, with the
    /// gain of the device.
    fn motors(&self, time: u64, gain: u16) -> (u32, u32) {
        let gain = u32::from(gain);
        match self.force {
            Force::Rumble { strong, weak } => (
                u32::from(strong) * gain / 0xffff,
                u32::from(weak) * gain / 0xffff,
            ),
            Force::Periodic {
                magnitude,
                envelope,
                ..
            } => {
                let level = self.envelope(i32::from(magnitude).abs(), envelope, time);
                let level = (level.clamp(0, 0x7fff) as u64 * u64::from(gain) / 0x7fff) as u32;
                (level, level)
            }
            _ => (0, 0),
        }
    }

    /// `apply_envelope` of `ff-memless`, on a magnitude.
    fn envelope(&self, value: i32, e: Envelope, time: u64) -> i32 {
        let length = u64::from(self.length);
        let (from, span, level) = if e.attack_length > 0 && time < u64::from(e.attack_length) {
            (time, e.attack_length, e.attack_level)
        } else if e.fade_length > 0
            && length > 0
            && time > length.saturating_sub(e.fade_length.into())
        {
            (length.saturating_sub(time), e.fade_length, e.fade_level)
        } else {
            return value;
        };
        let level = i64::from(level.min(0x7fff));
        let difference = i64::from(value) - level;
        (difference * from as i64 / i64::from(span) + level) as i32
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    Waiting,
    On(u64),
    Over,
}

/// The motors with the effects heard now, each with the time it has been heard.
pub fn combine<'a>(on: impl Iterator<Item = (&'a Effect, u64)>, gain: u16) -> (u16, u16) {
    let (strong, weak) = on.fold((0u32, 0u32), |sum, (effect, time)| {
        let m = effect.motors(time, gain);
        ((sum.0 + m.0).min(0xffff), (sum.1 + m.1).min(0xffff))
    });
    (strong as u16, weak as u16)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(words: &[(usize, u16)]) -> [u8; SIZE] {
        let mut b = [0; SIZE];
        for &(at, v) in words {
            b[at..at + 2].copy_from_slice(&v.to_le_bytes());
        }
        b
    }

    #[test]
    fn a_rumble_is_a_sine_where_there_is_no_rumble() {
        let e = Effect::parse(&bytes(&[
            (0, RUMBLE),
            (10, 100),
            (16, 0x6000),
            (18, 0x3000),
        ]));
        let e = e.unwrap().accepted(bit(PERIODIC) | bit(SINE)).unwrap();
        let Force::Periodic { magnitude, .. } = e.force else {
            panic!("{e:?}");
        };
        assert_eq!(magnitude, 0x1000 + 0x1000);
        assert_eq!(e.accepted(bit(CONSTANT)), None);
    }

    #[test]
    fn effects_wait_repeat_and_end() {
        let mut e = Effect::parse(&bytes(&[(0, RUMBLE), (10, 100), (12, 50)])).unwrap();
        let ms = Duration::from_millis;
        assert_eq!(e.at(2, ms(49)), Phase::Waiting);
        assert_eq!(e.at(2, ms(60)), Phase::On(10));
        assert_eq!(e.at(2, ms(160)), Phase::Waiting);
        assert_eq!(e.at(2, ms(299)), Phase::On(99));
        assert_eq!(e.at(2, ms(300)), Phase::Over);
        e.length = 0;
        assert_eq!(e.at(1, ms(100_000)), Phase::On(99_950));
    }

    #[test]
    fn motors_add_up_and_follow_the_gain_and_the_envelope() {
        let rumble = Effect::parse(&bytes(&[(0, RUMBLE), (16, 0x8000), (18, 0x4000)])).unwrap();
        // A sine of full magnitude that rises over 100 ms.
        let sine = bytes(&[(0, PERIODIC), (16, SINE), (20, 0x7fff), (26, 100)]);
        let sine = Effect::parse(&sine).unwrap();
        assert_eq!(
            combine([(&rumble, 0)].into_iter(), 0xffff),
            (0x8000, 0x4000)
        );
        assert_eq!(
            combine([(&rumble, 0)].into_iter(), 0x8000),
            (0x4000, 0x2000)
        );
        assert_eq!(combine([(&sine, 50)].into_iter(), 0xffff), (0x7ffe, 0x7ffe));
        assert_eq!(
            combine([(&rumble, 0), (&sine, 100)].into_iter(), 0xffff),
            (0xffff, 0xffff)
        );
    }
}
