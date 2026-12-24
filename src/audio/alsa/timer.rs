//! `/dev/snd/timer`: ticks of the periods of a PCM stream, which `dmix` and `dsnoop` wait on, and
//! of the system timer.

use super::card;
use super::pcm::Pcm;
use crate::ram::{RamNode, common};
use crate::sys::errno::*;
use crate::{mem, signals, sys, threads};
use std::sync::Arc;
use std::time::Duration;

/// `_IOC_NR` of the ioctls of type 'T'.
const PVERSION: u64 = 0x00;
const NEXT_DEVICE: u64 = 0x01;
const TREAD_OLD: u64 = 0x02;
const SELECT: u64 = 0x10;
const INFO: u64 = 0x11;
const PARAMS: u64 = 0x12;
const STATUS: u64 = 0x14;
const START: u64 = 0xa0;
const STOP: u64 = 0xa1;
const CONTINUE: u64 = 0xa2;
const PAUSE: u64 = 0xa3;
const TREAD_64: u64 = 0xa4;

/// `SNDRV_TIMER_CLASS_*`.
const GLOBAL: u64 = 1;
const PCM: u64 = 3;
const NONE: u64 = 0;

/// The system timer of a kernel of 250 Hz.
const JIFFY: u64 = 4_000_000;

/// What the descriptor chose and counted, shared with forked processes and with who receives it.
#[derive(Clone, Copy, Default)]
struct State {
    class: u64,
    /// The stream of a PCM timer: 0 playback, 1 capture.
    stream: u64,
    ticks: u64,
    running: u64,
    /// The position already counted.
    base: u64,
    pending: u64,
    /// `read` gives `struct snd_timer_tread`.
    tread: u64,
}

pub struct Timer {
    node: Arc<RamNode>,
}

impl Timer {
    pub fn new() -> Result<Timer, i64> {
        Ok(Timer {
            node: RamNode::new()?,
        })
    }

    pub fn export(&self) -> u64 {
        self.node.in_flight()
    }

    /// Before the descriptor goes to another container.
    pub fn send_away(&self, root: u32) {
        if self.node.migrate().is_ok() {
            self.node.deliver_to(root);
        }
    }

    pub fn import(no: u64) -> Timer {
        Timer {
            node: RamNode::receive(no),
        }
    }

    fn load(&self) -> State {
        let mut b = [[0u8; 8]; 7];
        self.node.read_at(0, b.as_flattened_mut());
        let [class, stream, ticks, running, base, pending, tread] = b.map(u64::from_le_bytes);
        State {
            class,
            stream,
            ticks,
            running,
            base,
            pending,
            tread,
        }
    }

    fn save(&self, s: &State) {
        let words = [
            s.class, s.stream, s.ticks, s.running, s.base, s.pending, s.tread,
        ];
        let _ = self
            .node
            .write_at(0, words.map(u64::to_le_bytes).as_flattened());
    }

    /// The nanoseconds of a tick.
    fn resolution(s: &State) -> u64 {
        match s.class {
            GLOBAL => JIFFY,
            PCM => Self::stream(s).map_or(0, |p| {
                let (_, period, rate) = p.progress();
                (period * 1_000_000_000).checked_div(rate).unwrap_or(0)
            }),
            _ => 0,
        }
    }

    fn stream(s: &State) -> Option<Arc<Pcm>> {
        let capture = s.stream != 0;
        let no = card::holder(capture)?;
        Some(Pcm::open_at(capture, RamNode::safe(no)))
    }

    /// How many ticks the source of the timer has had.
    fn position(s: &State) -> Option<u64> {
        match s.class {
            GLOBAL => Some(sys::clock(1).map_or(0, |d| d.as_nanos() as u64) / JIFFY),
            PCM => {
                let (hw, period, _) = Self::stream(s)?.progress();
                hw.checked_div(period)
            }
            _ => None,
        }
    }

    /// Counts the ticks since the last look.
    fn update(&self) -> State {
        let seen = self.load();
        // The position asks Windows: outside the lock of the tree.
        let position = (seen.running != 0).then(|| Self::position(&seen)).flatten();
        let _t = common::lock();
        let mut s = self.load();
        if let Some(position) = position
            && s.running != 0
        {
            // A stream that was prepared again counts from zero.
            let base = s.base.min(position);
            s.pending += position - base;
            s.base = position;
            self.save(&s);
        }
        s
    }

    pub fn ready(&self) -> bool {
        let s = self.update();
        s.pending >= s.ticks.max(1)
    }

    pub fn read(&self, buf: &mut [u8], without_wait: bool) -> i64 {
        let size = if self.load().tread != 0 { 32 } else { 8 };
        if buf.len() < size {
            return -EINVAL;
        }
        loop {
            let s = self.update();
            if s.pending >= s.ticks.max(1) {
                let resolution = Self::resolution(&s) as u32;
                let _t = common::lock();
                let mut s = self.load();
                let ticks = s.pending as u32;
                s.pending = 0;
                self.save(&s);
                let out = &mut buf[..size];
                out.fill(0);
                if size == 8 {
                    out[..4].copy_from_slice(&resolution.to_le_bytes());
                    out[4..8].copy_from_slice(&ticks.to_le_bytes());
                } else {
                    // `SNDRV_TIMER_EVENT_TICK`.
                    let now = sys::clock(1).unwrap_or_default();
                    out[..4].copy_from_slice(&1u32.to_le_bytes());
                    out[8..16].copy_from_slice(&now.as_secs().to_le_bytes());
                    out[16..24].copy_from_slice(&u64::from(now.subsec_nanos()).to_le_bytes());
                    out[24..28].copy_from_slice(&ticks.to_le_bytes());
                }
                return size as i64;
            }
            if without_wait {
                return -EAGAIN;
            }
            if signals::delivery() || threads::dying() {
                return -ERESTART;
            }
            signals::sleep_or(Duration::from_millis(2), &[]);
        }
    }

    pub fn ioctl(&self, nr: u64, arg: u64) -> i64 {
        if arg == 0 && !matches!(nr, START | STOP | CONTINUE | PAUSE) {
            return -EFAULT;
        }
        // SAFETY (all of them): the guest's structure or integer of the command.
        let get = |at: u64, width: usize| unsafe { mem::read(arg + at, width) };
        let put = |at: u64, width: usize, v: u64| unsafe { mem::write(arg + at, width, v) };
        let clear = |length: usize| unsafe { mem::slice_mut(arg, length) }.fill(0);
        let change = |f: &dyn Fn(&mut State)| {
            let _t = common::lock();
            let mut s = self.load();
            f(&mut s);
            self.save(&s);
        };
        match nr {
            PVERSION => put(0, 4, 0x0002_0007),
            TREAD_OLD | TREAD_64 => {
                let on = get(0, 4) != 0;
                change(&|s| s.tread = on.into());
            }
            // `struct snd_timer_id`: class, device class, card, device and subdevice. From "none"
            // the system timer, then the streams, then "none" again.
            NEXT_DEVICE => {
                let next = match get(0, 4) as i32 {
                    -1 => Some((GLOBAL, -1i64, 0, 0)),
                    1 => Some((PCM, 0, 0, 0)),
                    3 if get(16, 4) == 0 => Some((PCM, 0, 0, 1)),
                    _ => None,
                };
                let (class, card, device, subdevice) =
                    next.unwrap_or((u64::MAX, -1, u64::MAX, u64::MAX));
                for (at, v) in [
                    (0, class),
                    (4, 0),
                    (8, card as u64),
                    (12, device),
                    (16, subdevice),
                ] {
                    put(at, 4, v);
                }
            }
            SELECT => {
                let (class, card, device, subdevice) =
                    (get(0, 4), get(8, 4), get(12, 4), get(16, 4));
                let stream = subdevice & 1;
                let known = match class {
                    GLOBAL => device == 0,
                    PCM => card == 0 && device == 0 && subdevice < 2,
                    _ => false,
                };
                if !known {
                    return -ENODEV;
                }
                change(&|s| {
                    *s = State {
                        class,
                        stream,
                        ticks: 1,
                        tread: s.tread,
                        ..State::default()
                    };
                });
            }
            INFO => {
                let s = self.load();
                if s.class == NONE {
                    return -EBADFD;
                }
                let resolution = Self::resolution(&s);
                clear(232);
                put(
                    4,
                    4,
                    if s.class == GLOBAL {
                        u64::from(u32::MAX)
                    } else {
                        0
                    },
                );
                let (id, name) = if s.class == GLOBAL {
                    ("system", "system timer".to_string())
                } else {
                    let stream = if s.stream == 0 { "playback" } else { "capture" };
                    ("PCM", format!("PCM {stream} 0-0-0"))
                };
                // SAFETY: the two texts of the same structure.
                unsafe {
                    super::put_text(mem::slice_mut(arg + 8, 64), id);
                    super::put_text(mem::slice_mut(arg + 72, 80), &name);
                }
                put(160, 8, resolution);
            }
            PARAMS => {
                if self.load().class == NONE {
                    return -EBADFD;
                }
                let ticks = get(4, 4);
                if ticks == 0 {
                    return -EINVAL;
                }
                change(&|s| s.ticks = ticks);
            }
            STATUS => {
                let s = self.update();
                if s.class == NONE {
                    return -EBADFD;
                }
                let resolution = Self::resolution(&s);
                let now = sys::clock(1).unwrap_or_default();
                clear(96);
                put(0, 8, now.as_secs());
                put(8, 8, now.subsec_nanos().into());
                put(16, 4, resolution);
            }
            START | CONTINUE => {
                let s = self.load();
                if s.class == NONE {
                    return -EBADFD;
                }
                let position = Self::position(&s).unwrap_or(0);
                change(&|s| {
                    s.running = 1;
                    s.base = position;
                    if nr == START {
                        s.pending = 0;
                    }
                });
            }
            STOP | PAUSE => {
                if self.load().class == NONE {
                    return -EBADFD;
                }
                change(&|s| s.running = 0);
            }
            _ => return -ENOTTY,
        }
        0
    }
}
