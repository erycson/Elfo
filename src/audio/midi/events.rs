//! `struct snd_seq_event` and the bytes of MIDI it stands for.

/// Bytes of a `struct snd_seq_event`.
pub const SIZE: usize = 28;

pub const NOTE: u8 = 5;
pub const NOTEON: u8 = 6;
pub const NOTEOFF: u8 = 7;
pub const KEYPRESS: u8 = 8;
pub const CONTROLLER: u8 = 10;
pub const PGMCHANGE: u8 = 11;
pub const CHANPRESS: u8 = 12;
pub const PITCHBEND: u8 = 13;
pub const CONTROL14: u8 = 14;
pub const NONREGPARAM: u8 = 15;
pub const REGPARAM: u8 = 16;
pub const SONGPOS: u8 = 20;
pub const SONGSEL: u8 = 21;
pub const QFRAME: u8 = 22;
pub const START: u8 = 30;
pub const CONTINUE: u8 = 31;
pub const STOP: u8 = 32;
pub const SETPOS_TICK: u8 = 33;
pub const SETPOS_TIME: u8 = 34;
pub const TEMPO: u8 = 35;
pub const CLOCK: u8 = 36;
pub const TICK: u8 = 37;
pub const QUEUE_SKEW: u8 = 38;
pub const TUNE_REQUEST: u8 = 40;
pub const RESET: u8 = 41;
pub const SENSING: u8 = 42;
pub const CLIENT_START: u8 = 60;
pub const CLIENT_EXIT: u8 = 61;
pub const CLIENT_CHANGE: u8 = 62;
pub const PORT_START: u8 = 63;
pub const PORT_EXIT: u8 = 64;
pub const PORT_CHANGE: u8 = 65;
pub const PORT_SUBSCRIBED: u8 = 66;
pub const PORT_UNSUBSCRIBED: u8 = 67;
pub const SYSEX: u8 = 130;

/// The bits of the flags.
pub const REAL: u8 = 1;
pub const RELATIVE: u8 = 2;
const LENGTH_MASK: u8 = 3 << 2;
pub const VARIABLE: u8 = 1 << 2;

/// The queue of an event that is not scheduled.
pub const DIRECT: u8 = 253;

/// An event and the data that follows one of variable length.
#[derive(Clone, PartialEq, Debug)]
pub struct Event {
    pub head: [u8; SIZE],
    pub data: Vec<u8>,
}

impl Event {
    pub fn new(kind: u8) -> Event {
        let mut head = [0; SIZE];
        head[0] = kind;
        head[3] = DIRECT;
        Event {
            head,
            data: Vec::new(),
        }
    }

    pub fn kind(&self) -> u8 {
        self.head[0]
    }

    pub fn flags(&self) -> u8 {
        self.head[1]
    }

    pub fn queue(&self) -> u8 {
        self.head[3]
    }

    pub fn source(&self) -> (u8, u8) {
        (self.head[12], self.head[13])
    }

    pub fn dest(&self) -> (u8, u8) {
        (self.head[14], self.head[15])
    }

    pub fn set_source(&mut self, (client, port): (u8, u8)) {
        (self.head[12], self.head[13]) = (client, port);
    }

    pub fn set_dest(&mut self, (client, port): (u8, u8)) {
        (self.head[14], self.head[15]) = (client, port);
    }

    fn word(&self, at: usize) -> u32 {
        u32::from_le_bytes(self.head[at..at + 4].try_into().expect("four bytes"))
    }

    fn set_word(&mut self, at: usize, v: u32) {
        self.head[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }

    /// The time: ticks, or nanoseconds when [`REAL`].
    pub fn time(&self) -> u64 {
        if self.flags() & REAL == 0 {
            u64::from(self.word(4))
        } else {
            u64::from(self.word(4)) * 1_000_000_000 + u64::from(self.word(8))
        }
    }

    pub fn set_time(&mut self, queue: u8, real: bool, time: u64) {
        self.head[3] = queue;
        self.head[1] = self.head[1] & !(REAL | RELATIVE) | u8::from(real);
        if real {
            self.set_word(4, (time / 1_000_000_000) as u32);
            self.set_word(8, (time % 1_000_000_000) as u32);
        } else {
            self.set_word(4, time as u32);
            self.set_word(8, 0);
        }
    }

    /// The twelve bytes of the data of the event.
    pub fn payload(&self) -> &[u8] {
        &self.head[16..]
    }

    /// The first and second word of a `struct snd_seq_ev_ctrl`.
    pub fn control(&self) -> (u32, i32) {
        (self.word(20), self.word(24) as i32)
    }

    /// The duration of a note.
    pub fn duration(&self) -> u32 {
        self.word(20)
    }

    fn channel(kind: u8, channel: u8, param: u32, value: i32) -> Event {
        let mut e = Event::new(kind);
        e.head[16] = channel;
        e.set_word(20, param);
        e.set_word(24, value as u32);
        e
    }

    fn note(kind: u8, channel: u8, note: u8, velocity: u8) -> Event {
        let mut e = Event::new(kind);
        e.head[16..19].copy_from_slice(&[channel, note, velocity]);
        e
    }

    fn sysex(data: Vec<u8>) -> Event {
        let mut e = Event::new(SYSEX);
        e.head[1] = VARIABLE;
        e.set_word(16, data.len() as u32);
        e.data = data;
        e
    }

    /// The event at the start of what a program writes, and the bytes it takes.
    pub fn parse(bytes: &[u8]) -> Option<(Event, usize)> {
        let head: [u8; SIZE] = bytes.get(..SIZE)?.try_into().ok()?;
        let mut e = Event {
            head,
            data: Vec::new(),
        };
        if e.flags() & LENGTH_MASK != VARIABLE {
            return Some((e, SIZE));
        }
        let length = (e.word(16) & 0x3fff_ffff) as usize;
        e.data = bytes.get(SIZE..SIZE.checked_add(length)?)?.to_vec();
        Some((e, SIZE + length))
    }

    /// The bytes `read` gives: data of variable length is padded to whole events.
    pub fn encoded(&self) -> Vec<u8> {
        let mut out = self.head.to_vec();
        if self.flags() & LENGTH_MASK == VARIABLE {
            out[16..20].copy_from_slice(&(self.data.len() as u32).to_le_bytes());
            out.extend_from_slice(&self.data);
            out.resize(SIZE + self.data.len().div_ceil(SIZE) * SIZE, 0);
        }
        out
    }

    /// The message of MIDI a device is sent for the event; empty for the others.
    pub fn midi(&self) -> Vec<u8> {
        let channel = self.head[16] & 0x0f;
        let [note, velocity] = [self.head[17] & 0x7f, self.head[18] & 0x7f];
        let (param, value) = self.control();
        let low = |v: i64| (v & 0x7f) as u8;
        let high = |v: i64| (v >> 7 & 0x7f) as u8;
        let status = |base: u8| base | channel;
        let value = i64::from(value);
        match self.kind() {
            NOTEON => vec![status(0x90), note, velocity],
            NOTEOFF => vec![status(0x80), note, velocity],
            KEYPRESS => vec![status(0xa0), note, velocity],
            CONTROLLER => vec![status(0xb0), low(param.into()), low(value)],
            PGMCHANGE => vec![status(0xc0), low(value)],
            CHANPRESS => vec![status(0xd0), low(value)],
            PITCHBEND => vec![status(0xe0), low(value + 8192), high(value + 8192)],
            CONTROL14 if param < 32 => vec![
                status(0xb0),
                param as u8,
                high(value),
                status(0xb0),
                param as u8 + 32,
                low(value),
            ],
            CONTROL14 => vec![status(0xb0), low(param.into()), low(value)],
            NONREGPARAM | REGPARAM => {
                let base = if self.kind() == REGPARAM { 100 } else { 98 };
                let param = i64::from(param);
                vec![
                    status(0xb0),
                    base + 1,
                    high(param),
                    status(0xb0),
                    base,
                    low(param),
                    status(0xb0),
                    6,
                    high(value),
                    status(0xb0),
                    38,
                    low(value),
                ]
            }
            SONGPOS => vec![0xf2, low(value), high(value)],
            SONGSEL => vec![0xf3, low(value)],
            QFRAME => vec![0xf1, low(value)],
            START => vec![0xfa],
            CONTINUE => vec![0xfb],
            STOP => vec![0xfc],
            CLOCK => vec![0xf8],
            TICK => vec![0xf9],
            TUNE_REQUEST => vec![0xf6],
            RESET => vec![0xff],
            SENSING => vec![0xfe],
            SYSEX => self.data.clone(),
            _ => Vec::new(),
        }
    }
}

/// Turns the bytes a device sends into events, with running status and system exclusive
/// messages in as many pieces as they come.
#[derive(Default)]
pub struct Decoder {
    status: u8,
    have: Vec<u8>,
    sysex: Option<Vec<u8>>,
}

impl Decoder {
    pub fn push(&mut self, bytes: &[u8]) -> Vec<Event> {
        let mut out = Vec::new();
        for &b in bytes {
            if b >= 0xf8 {
                // Real time messages come in the middle of others.
                let kind = match b {
                    0xf8 => CLOCK,
                    0xf9 => TICK,
                    0xfa => START,
                    0xfb => CONTINUE,
                    0xfc => STOP,
                    0xfe => SENSING,
                    0xff => RESET,
                    _ => continue,
                };
                out.push(Event::new(kind));
                continue;
            }
            if let Some(mut data) = self.sysex.take() {
                if b < 0x80 {
                    data.push(b);
                    self.sysex = Some(data);
                    continue;
                }
                data.push(0xf7);
                out.push(Event::sysex(data));
                if b == 0xf7 {
                    continue;
                }
            }
            if b >= 0x80 {
                self.have.clear();
                self.status = 0;
                match b {
                    0xf0 => self.sysex = Some(vec![0xf0]),
                    0xf6 => out.push(Event::new(TUNE_REQUEST)),
                    0xf7 => {}
                    _ => self.status = b,
                }
                continue;
            }
            if self.status == 0 {
                continue;
            }
            self.have.push(b);
            let wanted = match self.status {
                0xc0..=0xdf | 0xf1 | 0xf3 => 1,
                0x80..=0xbf | 0xe0..=0xef | 0xf2 => 2,
                _ => 0,
            };
            if wanted == 0 || self.have.len() < wanted {
                continue;
            }
            let channel = self.status & 0x0f;
            let (a, b) = (self.have[0], *self.have.get(1).unwrap_or(&0));
            let wide = i32::from(b) << 7 | i32::from(a);
            out.push(match self.status {
                0x80..=0x8f => Event::note(NOTEOFF, channel, a, b),
                0x90..=0x9f => Event::note(NOTEON, channel, a, b),
                0xa0..=0xaf => Event::note(KEYPRESS, channel, a, b),
                0xb0..=0xbf => Event::channel(CONTROLLER, channel, a.into(), b.into()),
                0xc0..=0xcf => Event::channel(PGMCHANGE, channel, 0, a.into()),
                0xd0..=0xdf => Event::channel(CHANPRESS, channel, 0, a.into()),
                0xe0..=0xef => Event::channel(PITCHBEND, channel, 0, wide - 8192),
                0xf1 => Event::channel(QFRAME, 0, 0, a.into()),
                0xf2 => Event::channel(SONGPOS, 0, 0, wide),
                _ => Event::channel(SONGSEL, 0, 0, a.into()),
            });
            self.have.clear();
            // Messages of the system have no running status.
            if self.status >= 0xf0 {
                self.status = 0;
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_become_events_and_back() {
        let mut d = Decoder::default();
        let bytes = [
            0x93, 60, 100, 62, 90, 0xe0, 0x00, 0x40, 0xf0, 1, 2, 0xf8, 0xf7, 0xc5, 7,
        ];
        let events = d.push(&bytes);
        let kinds: Vec<u8> = events.iter().map(Event::kind).collect();
        assert_eq!(kinds, [NOTEON, NOTEON, PITCHBEND, CLOCK, SYSEX, PGMCHANGE]);
        assert_eq!(events[1].midi(), [0x93, 62, 90]);
        assert_eq!(events[2].midi(), [0xe0, 0x00, 0x40]);
        assert_eq!(events[4].midi(), [0xf0, 1, 2, 0xf7]);
        assert_eq!(events[5].midi(), [0xc5, 7]);
        let written = events[4].encoded();
        assert_eq!(written.len(), 2 * SIZE);
        let (read, length) = Event::parse(&written).unwrap();
        assert_eq!((read.data.len(), length), (4, SIZE + 4));
    }
}
