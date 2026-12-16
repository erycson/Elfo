//! Made-up devices for the tests, when `ELFO_AUDIO_TEST` names a file: what is played is
//! appended to it at the pace of its rate, what is recorded is a constant level, and the mixer
//! is in memory. Nothing is heard and the volume of the user is left alone.

use super::super::{
    CAPTURE, CLOSE, INFO, MIXER, MIXER_MUTE, MIXER_VOLUME, OPEN, READ, RESET, START, STOP, WRITE,
};
use std::collections::HashMap;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::Instant;

/// The level of every recorded sample.
const LEVEL: f32 = 0.125;

pub fn file() -> Option<&'static PathBuf> {
    static FILE: OnceLock<Option<PathBuf>> = OnceLock::new();
    FILE.get_or_init(|| std::env::var_os("ELFO_AUDIO_TEST").map(PathBuf::from))
        .as_ref()
}

struct Stream {
    capture: bool,
    rate: u32,
    channels: u32,
    frames: u32,
    /// When it last started, while it runs.
    since: Option<Instant>,
    /// Frames waiting to be played (or recorded) when it last stopped or was looked at.
    queued: f64,
}

impl Stream {
    /// Accounts the time that passed.
    fn pass(&mut self) {
        if let Some(since) = self.since.replace(Instant::now()) {
            let n = since.elapsed().as_secs_f64() * f64::from(self.rate);
            self.queued = if self.capture {
                (self.queued + n).min(f64::from(self.frames))
            } else {
                (self.queued - n).max(0.0)
            };
        }
    }
}

#[derive(Default)]
struct Fake {
    streams: HashMap<u32, Stream>,
    /// (level of each channel, muted) of playing and of recording.
    mixer: [Option<([u32; 2], bool)>; 2],
}

static FAKE: LazyLock<Mutex<Fake>> = LazyLock::new(Mutex::default);

pub fn answer(
    op: u8,
    id: u32,
    word: &dyn Fn(usize) -> Option<u32>,
    data: &[u8],
) -> Option<Vec<u8>> {
    let mut fake = FAKE.lock().unwrap_or_else(|e| e.into_inner());
    let mut reply = vec![1u8];
    let mut put = |v: u32| reply.extend_from_slice(&v.to_le_bytes());
    match op {
        INFO => {
            put(48_000);
            put(2);
        }
        OPEN => {
            let capture = word(1)? & CAPTURE != 0;
            let stream = Stream {
                capture,
                rate: word(2)?.max(1),
                channels: word(3)?.clamp(1, 32),
                frames: word(5)?,
                since: capture.then(Instant::now),
                queued: 0.0,
            };
            put(stream.frames);
            fake.streams.insert(id, stream);
        }
        MIXER | MIXER_VOLUME | MIXER_MUTE => {
            let mixer = fake.mixer[usize::from(id != 0)].get_or_insert(([50, 50], false));
            match op {
                MIXER_VOLUME => *mixer.0.get_mut(word(1)? as usize)? = word(2)?,
                MIXER_MUTE => mixer.1 = word(1)? != 0,
                _ => {
                    // Two channels of 100 steps of half a decibel.
                    for v in [2, 100, -5000i32 as u32, 50, u32::from(mixer.1)] {
                        put(v);
                    }
                    put(mixer.0[0]);
                    put(mixer.0[1]);
                }
            }
        }
        CLOSE => {
            fake.streams.remove(&id);
        }
        _ => {
            let s = fake.streams.get_mut(&id)?;
            s.pass();
            match op {
                WRITE => {
                    let size = s.channels as usize * 4;
                    let room = f64::from(s.frames) - s.queued.ceil();
                    let n = (data.len() / size).min(room.max(0.0) as usize);
                    let mut out = std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(file()?)
                        .ok()?;
                    out.write_all(&data[..n * size]).ok()?;
                    s.queued += n as f64;
                    if n != 0 && s.since.is_none() {
                        s.since = Some(Instant::now());
                    }
                    put(n as u32);
                    put(s.queued.ceil() as u32);
                }
                READ => {
                    let n = s.queued as usize;
                    s.queued -= n as f64;
                    for _ in 0..n * s.channels as usize {
                        put(LEVEL.to_bits());
                    }
                }
                START if s.since.is_none() => s.since = Some(Instant::now()),
                STOP => s.since = None,
                RESET => s.queued = 0.0,
                START => {}
                _ => return None,
            }
        }
    }
    Some(reply)
}
