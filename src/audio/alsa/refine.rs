//! `SNDRV_PCM_IOCTL_HW_REFINE`: narrows the configuration space a program asks about to what
//! the device can do, with the interval arithmetic and the rules of the kernel, so that the
//! values `alsa-lib` picks from the answer hold together.

/// `struct snd_pcm_hw_params`.
pub const SIZE: usize = 608;

/// The parameters that are intervals, from `SAMPLE_BITS` (8) to `TICK_TIME` (19).
pub const SAMPLE_BITS: usize = 0;
pub const FRAME_BITS: usize = 1;
pub const CHANNELS: usize = 2;
pub const RATE: usize = 3;
pub const PERIOD_TIME: usize = 4;
pub const PERIOD_SIZE: usize = 5;
pub const PERIOD_BYTES: usize = 6;
pub const PERIODS: usize = 7;
pub const BUFFER_TIME: usize = 8;
pub const BUFFER_SIZE: usize = 9;
pub const BUFFER_BYTES: usize = 10;
pub const TICK_TIME: usize = 11;
const COUNT: usize = 12;

/// Access types: mmap and read/write, interleaved or not.
const ACCESSES: u32 = 1 << 0 | 1 << 1 | 1 << 3 | 1 << 4;
/// The formats the device takes (`SNDRV_PCM_FORMAT_*`), with the PulseAudio one that converts
/// each and the bits of a sample in memory and of value.
pub const FORMATS: [(u32, u8, u32, u32); 13] = [
    (1, 0, 8, 8),
    (2, 3, 16, 16),
    (3, 4, 16, 16),
    (6, 11, 32, 24),
    (7, 12, 32, 24),
    (10, 7, 32, 32),
    (11, 8, 32, 32),
    (14, 5, 32, 32),
    (15, 6, 32, 32),
    (20, 2, 8, 8),
    (21, 1, 8, 8),
    (32, 9, 24, 24),
    (33, 10, 24, 24),
];
/// Interleaved and not, mmap, block transfer, pause.
const INFO: u32 = 0x1 | 0x2 | 0x100 | 0x200 | 0x10000 | 0x80000;

const INTERVALS: usize = 260;

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Interval {
    pub min: u32,
    pub max: u32,
    pub open_min: bool,
    pub open_max: bool,
    pub integer: bool,
    pub empty: bool,
}

impl Interval {
    fn range(min: u32, max: u32) -> Interval {
        Interval {
            min,
            max,
            open_min: false,
            open_max: false,
            integer: false,
            empty: false,
        }
    }

    fn one(v: u32) -> Interval {
        Interval {
            integer: true,
            ..Interval::range(v, v)
        }
    }

    /// The smallest value inside.
    pub fn first(&self) -> u32 {
        self.min + u32::from(self.open_min)
    }

    /// The greatest value inside.
    pub fn last(&self) -> u32 {
        self.max - u32::from(self.open_max)
    }

    /// `snd_interval_refine`: the part of `self` that is also in `v`; whether it changed.
    fn refine(&mut self, v: Interval) -> bool {
        if self.empty {
            return false;
        }
        let before = *self;
        if self.min < v.min {
            (self.min, self.open_min) = (v.min, v.open_min);
        } else if self.min == v.min {
            self.open_min |= v.open_min;
        }
        if self.max > v.max {
            (self.max, self.open_max) = (v.max, v.open_max);
        } else if self.max == v.max {
            self.open_max |= v.open_max;
        }
        self.integer |= v.integer;
        if self.integer {
            if self.open_min {
                self.min = self.min.saturating_add(1);
                self.open_min = false;
            }
            if self.open_max {
                self.max = self.max.saturating_sub(1);
                self.open_max = false;
            }
        } else if !self.open_min && !self.open_max && self.min == self.max {
            self.integer = true;
        }
        if self.min > self.max || (self.min == self.max && (self.open_min || self.open_max)) {
            self.empty = true;
        }
        *self != before
    }
}

fn clamp(v: u128) -> u32 {
    v.min(u128::from(u32::MAX)) as u32
}

/// `a * b / k`, of two intervals.
fn times_over(a: Interval, b: Interval, k: u32) -> Interval {
    let (low, high) = (
        u128::from(a.min) * u128::from(b.min),
        u128::from(a.max) * u128::from(b.max),
    );
    let k = u128::from(k);
    let mut r = Interval::range(clamp(low / k), clamp(high / k));
    r.open_min = !low.is_multiple_of(k) || a.open_min || b.open_min;
    if high.is_multiple_of(k) {
        r.open_max = a.open_max || b.open_max;
    } else {
        r.max = r.max.saturating_add(1);
        r.open_max = true;
    }
    r
}

/// `a * k / b`, of two intervals.
fn scaled_by(a: Interval, k: u32, b: Interval) -> Interval {
    let k = u128::from(k);
    let low = u128::from(a.min) * k;
    let (min, rest) = match b.max {
        0 => (u32::MAX, 0),
        d => (clamp(low / u128::from(d)), low % u128::from(d)),
    };
    let mut r = Interval::range(min, u32::MAX);
    r.open_min = rest != 0 || a.open_min || b.open_max;
    if b.min > 0 {
        let (high, d) = (u128::from(a.max) * k, u128::from(b.min));
        r.max = clamp(high / d);
        if high.is_multiple_of(d) {
            r.open_max = a.open_max || b.open_min;
        } else {
            r.max = r.max.saturating_add(1);
            r.open_max = true;
        }
    }
    r
}

/// The configuration space: the three masks and the intervals.
#[derive(Clone, Copy, PartialEq)]
pub struct Params {
    pub access: u32,
    pub formats: u64,
    pub subformats: u32,
    pub intervals: [Interval; COUNT],
}

impl Params {
    pub fn read(raw: &[u8; SIZE]) -> Params {
        let word = |at: usize| u32::from_le_bytes(raw[at..at + 4].try_into().expect("4 bytes"));
        let intervals = std::array::from_fn(|k| {
            let at = INTERVALS + k * 12;
            let flags = word(at + 8);
            Interval {
                min: word(at),
                max: word(at + 4),
                open_min: flags & 1 != 0,
                open_max: flags & 2 != 0,
                integer: flags & 4 != 0,
                empty: flags & 8 != 0,
            }
        });
        Params {
            access: word(4),
            formats: u64::from(word(36)) | u64::from(word(40)) << 32,
            subformats: word(68),
            intervals,
        }
    }

    pub fn write(&self, raw: &mut [u8; SIZE]) {
        let before = Params::read(raw);
        let mut put = |at: usize, v: u32| raw[at..at + 4].copy_from_slice(&v.to_le_bytes());
        put(4, self.access);
        put(36, self.formats as u32);
        put(40, (self.formats >> 32) as u32);
        put(68, self.subformats);
        let mut changed = u32::from(before.access != self.access)
            | u32::from(before.formats != self.formats) << 1
            | u32::from(before.subformats != self.subformats) << 2;
        for (k, i) in self.intervals.iter().enumerate() {
            let at = INTERVALS + k * 12;
            put(at, i.min);
            put(at + 4, i.max);
            let flags = u32::from(i.open_min)
                | u32::from(i.open_max) << 1
                | u32::from(i.integer) << 2
                | u32::from(i.empty) << 3;
            put(at + 8, flags);
            changed |= u32::from(before.intervals[k] != *i) << (8 + k);
        }
        // rmask, cmask, info.
        put(512, 0);
        put(516, changed);
        put(520, INFO);
        let formats = FORMATS.iter().filter(|f| self.formats >> f.0 & 1 != 0);
        put(524, formats.map(|f| f.3).max().unwrap_or(0));
        let rate = self.intervals[RATE];
        if rate.min == rate.max {
            put(528, rate.min);
            put(532, 1);
        }
        raw[536..544].fill(0);
    }

    fn narrow(&mut self, k: usize, v: Interval) -> bool {
        self.intervals[k].refine(v)
    }

    /// Applies what the device can do and the relations between the parameters; false if
    /// nothing is left.
    pub fn refine(&mut self) -> bool {
        self.access &= ACCESSES;
        self.formats &= FORMATS.iter().fold(0, |m, f| m | 1 << f.0);
        self.subformats &= 1;
        let limits = [
            (CHANNELS, 1, 8, true),
            (RATE, 4000, 192_000, false),
            (PERIOD_BYTES, 64, 1 << 21, false),
            (PERIODS, 1, 1024, false),
            (BUFFER_BYTES, 128, 1 << 22, false),
            (PERIOD_SIZE, 1, 1 << 20, true),
            (BUFFER_SIZE, 1, 1 << 22, true),
        ];
        for (k, min, max, integer) in limits {
            let mut i = Interval::range(min, max);
            i.integer = integer;
            self.narrow(k, i);
        }
        for _ in 0..1000 {
            let before = *self;
            self.rules();
            if *self == before {
                break;
            }
        }
        self.access != 0
            && self.formats != 0
            && self.subformats != 0
            && self.intervals.iter().all(|i| !i.empty)
    }

    fn rules(&mut self) {
        // The bits of a sample follow the format, and the formats the bits.
        let bits = self.intervals[SAMPLE_BITS];
        for f in FORMATS {
            if f.2 < bits.first() || f.2 > bits.last() {
                self.formats &= !(1 << f.0);
            }
        }
        let widths = || {
            FORMATS
                .iter()
                .filter(|f| self.formats >> f.0 & 1 != 0)
                .map(|f| f.2)
        };
        if let (Some(min), Some(max)) = (widths().min(), widths().max()) {
            let mut i = Interval::range(min, max);
            i.integer = true;
            self.narrow(SAMPLE_BITS, i);
        }
        let eight = 8;
        let million = 1_000_000;
        self.narrow(
            SAMPLE_BITS,
            scaled_by(self.intervals[FRAME_BITS], 1, self.intervals[CHANNELS]),
        );
        self.narrow(
            FRAME_BITS,
            times_over(self.intervals[SAMPLE_BITS], self.intervals[CHANNELS], 1),
        );
        self.narrow(
            CHANNELS,
            scaled_by(self.intervals[FRAME_BITS], 1, self.intervals[SAMPLE_BITS]),
        );
        self.narrow(
            FRAME_BITS,
            scaled_by(
                self.intervals[PERIOD_BYTES],
                eight,
                self.intervals[PERIOD_SIZE],
            ),
        );
        self.narrow(
            FRAME_BITS,
            scaled_by(
                self.intervals[BUFFER_BYTES],
                eight,
                self.intervals[BUFFER_SIZE],
            ),
        );
        self.narrow(
            RATE,
            scaled_by(
                self.intervals[PERIOD_SIZE],
                million,
                self.intervals[PERIOD_TIME],
            ),
        );
        self.narrow(
            RATE,
            scaled_by(
                self.intervals[BUFFER_SIZE],
                million,
                self.intervals[BUFFER_TIME],
            ),
        );
        self.narrow(
            PERIODS,
            scaled_by(self.intervals[BUFFER_SIZE], 1, self.intervals[PERIOD_SIZE]),
        );
        self.narrow(
            PERIOD_SIZE,
            scaled_by(self.intervals[BUFFER_SIZE], 1, self.intervals[PERIODS]),
        );
        self.narrow(
            PERIOD_SIZE,
            scaled_by(
                self.intervals[PERIOD_BYTES],
                eight,
                self.intervals[FRAME_BITS],
            ),
        );
        self.narrow(
            PERIOD_SIZE,
            times_over(self.intervals[PERIOD_TIME], self.intervals[RATE], million),
        );
        self.narrow(
            BUFFER_SIZE,
            times_over(self.intervals[PERIOD_SIZE], self.intervals[PERIODS], 1),
        );
        self.narrow(
            BUFFER_SIZE,
            scaled_by(
                self.intervals[BUFFER_BYTES],
                eight,
                self.intervals[FRAME_BITS],
            ),
        );
        self.narrow(
            BUFFER_SIZE,
            times_over(self.intervals[BUFFER_TIME], self.intervals[RATE], million),
        );
        self.narrow(
            PERIOD_BYTES,
            times_over(
                self.intervals[PERIOD_SIZE],
                self.intervals[FRAME_BITS],
                eight,
            ),
        );
        self.narrow(
            BUFFER_BYTES,
            times_over(
                self.intervals[BUFFER_SIZE],
                self.intervals[FRAME_BITS],
                eight,
            ),
        );
        self.narrow(
            PERIOD_TIME,
            scaled_by(self.intervals[PERIOD_SIZE], million, self.intervals[RATE]),
        );
        self.narrow(
            BUFFER_TIME,
            scaled_by(self.intervals[BUFFER_SIZE], million, self.intervals[RATE]),
        );
        self.narrow(TICK_TIME, Interval::range(0, u32::MAX));
    }

    /// Fixes each parameter to one value, as `HW_PARAMS` does with what is still open.
    pub fn choose(&mut self) -> bool {
        self.access &= self.access.wrapping_neg();
        self.formats &= self.formats.wrapping_neg();
        for (k, last) in [
            (CHANNELS, false),
            (RATE, false),
            (PERIOD_SIZE, false),
            (BUFFER_SIZE, true),
        ] {
            if !self.refine() {
                return false;
            }
            let i = self.intervals[k];
            self.narrow(k, Interval::one(if last { i.last() } else { i.first() }));
        }
        self.refine()
    }

    /// (access, format, channels, rate, period, buffer) of a chosen configuration.
    pub fn chosen(&self) -> (u32, u32, u32, u32, u32, u32) {
        let at = |k: usize| self.intervals[k].first();
        (
            self.access.trailing_zeros(),
            self.formats.trailing_zeros(),
            at(CHANNELS),
            at(RATE),
            at(PERIOD_SIZE),
            at(BUFFER_SIZE),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn any() -> Params {
        Params {
            access: u32::MAX,
            formats: u64::MAX,
            subformats: u32::MAX,
            intervals: [Interval::range(0, u32::MAX); COUNT],
        }
    }

    #[test]
    fn a_stereo_stream_of_half_a_second_holds_together() {
        let mut p = any();
        assert!(p.refine());
        // What `aplay` asks: CD sound, a buffer of half a second in four periods.
        p.formats = 1 << 2;
        p.intervals[CHANNELS] = Interval::one(2);
        p.intervals[RATE] = Interval::one(44_100);
        p.intervals[BUFFER_TIME] = Interval::one(500_000);
        assert!(p.refine());
        assert_eq!(p.intervals[BUFFER_SIZE], Interval::one(22_050));
        // No whole number of frames lasts exactly an eighth of a second at this rate.
        p.intervals[PERIOD_TIME] = Interval::range(125_000, 125_100);
        assert!(p.choose());
        let (access, format, channels, rate, period, buffer) = p.chosen();
        assert_eq!((access, format, channels, rate), (0, 2, 2, 44_100));
        assert!((5512..=5513).contains(&period), "{period}");
        assert_eq!(buffer, 22_050);
        assert_eq!(p.intervals[FRAME_BITS], Interval::one(32));
    }

    #[test]
    fn what_the_device_cannot_do_leaves_nothing() {
        let mut p = any();
        p.intervals[CHANNELS] = Interval::one(64);
        assert!(!p.refine());
    }
}
