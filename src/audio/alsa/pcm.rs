//! A PCM device of the card (`/dev/snd/pcmC0D0p` and `c`), as the kernel's: the states of the
//! stream, its pointers into the ring buffer and the ioctls that move them. The samples go to and
//! come from a stream of Windows whose buffer is the one of the program; how much of it is still
//! to be played tells where the hardware is.
//!
//! The pointers and the ring are RAM files, shared with forked processes, and the ring is what
//! `mmap` gives the program.

use super::super::server::{Layout, default_map, host, le};
use super::super::{ALSA_STREAM, CAPTURE, CLOSE, OPEN, READ, RESET, START, STOP, WRITE};
use super::refine::{FORMATS, Params, SIZE};
use crate::ram::RamNode;
use crate::sys::errno::*;
use crate::{mem, signals, sys, threads};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// `snd_pcm_state_t`.
const OPEN_STATE: u64 = 0;
const SETUP: u64 = 1;
const PREPARED: u64 = 2;
const RUNNING: u64 = 3;
const XRUN: u64 = 4;
const DRAINING: u64 = 5;
const PAUSED: u64 = 6;

/// `_IOC_NR` of the ioctls of type 'A'.
const PVERSION: u64 = 0x00;
const INFO: u64 = 0x01;
const TSTAMP: u64 = 0x02;
const TTSTAMP: u64 = 0x03;
const USER_PVERSION: u64 = 0x04;
const HW_REFINE: u64 = 0x10;
const HW_PARAMS: u64 = 0x11;
const HW_FREE: u64 = 0x12;
const SW_PARAMS: u64 = 0x13;
const STATUS: u64 = 0x20;
const DELAY: u64 = 0x21;
const HWSYNC: u64 = 0x22;
const SYNC_PTR: u64 = 0x23;
const STATUS_EXT: u64 = 0x24;
const CHANNEL_INFO: u64 = 0x32;
const PREPARE: u64 = 0x40;
const RESET_POINTERS: u64 = 0x41;
const START_STREAM: u64 = 0x42;
const DROP: u64 = 0x43;
const DRAIN: u64 = 0x44;
const PAUSE: u64 = 0x45;
const REWIND: u64 = 0x46;
const RESUME: u64 = 0x47;
const XRUN_NOW: u64 = 0x48;
const FORWARD: u64 = 0x49;
const WRITEI: u64 = 0x50;
const READI: u64 = 0x51;
const WRITEN: u64 = 0x52;
const READN: u64 = 0x53;

/// The version of the PCM protocol of Linux 6.1.
const PROTOCOL: u32 = 0x0002_000f;

/// The state of a stream. Positions count frames since `PREPARE`.
#[derive(Clone, Copy, Default)]
#[repr(C)]
struct State {
    state: u64,
    access: u64,
    format: u64,
    channels: u64,
    rate: u64,
    period: u64,
    buffer: u64,
    avail_min: u64,
    start_threshold: u64,
    stop_threshold: u64,
    /// What the program wrote or read.
    appl: u64,
    /// What the hardware played or recorded.
    hw: u64,
    /// What was given to Windows.
    pushed: u64,
    monotonic: u64,
    avail_max: u64,
    triggered: u64,
}

const WORDS: usize = size_of::<State>() / 8;

pub struct Pcm {
    pub capture: bool,
    state: Arc<RamNode>,
    pub ring: Arc<RamNode>,
    /// The number of its stream on the Windows side.
    stream: u32,
    /// The process that closes that stream.
    owner: u32,
    /// Serializes the threads of the process; not held while a call waits.
    lock: Mutex<()>,
}

/// A stream number that no other stream of the container has: the server's count up from zero.
fn new_stream() -> u32 {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let pid = std::process::id() & 0x000f_ffff;
    ALSA_STREAM | pid << 11 | (NEXT.fetch_add(1, Relaxed) & 0x7ff)
}

impl State {
    fn words(&self) -> [u64; WORDS] {
        [
            self.state,
            self.access,
            self.format,
            self.channels,
            self.rate,
            self.period,
            self.buffer,
            self.avail_min,
            self.start_threshold,
            self.stop_threshold,
            self.appl,
            self.hw,
            self.pushed,
            self.monotonic,
            self.avail_max,
            self.triggered,
        ]
    }

    fn of(w: [u64; WORDS]) -> State {
        State {
            state: w[0],
            access: w[1],
            format: w[2],
            channels: w[3],
            rate: w[4],
            period: w[5],
            buffer: w[6],
            avail_min: w[7],
            start_threshold: w[8],
            stop_threshold: w[9],
            appl: w[10],
            hw: w[11],
            pushed: w[12],
            monotonic: w[13],
            avail_max: w[14],
            triggered: w[15],
        }
    }

    /// The pointers wrap at the greatest multiple of the buffer that fits a `long`.
    fn boundary(&self) -> u64 {
        let buffer = self.buffer.max(1);
        let mut b = buffer;
        while b * 2 <= i64::MAX as u64 - buffer {
            b *= 2;
        }
        b
    }

    /// The bytes of one sample.
    fn width(&self) -> u64 {
        FORMATS
            .iter()
            .find(|f| u64::from(f.0) == self.format)
            .map_or(2, |f| u64::from(f.2 / 8))
    }

    fn frame(&self) -> u64 {
        self.width() * self.channels
    }

    fn interleaved(&self) -> bool {
        matches!(self.access, 0 | 3)
    }

    /// Frames that may be written, or read.
    fn avail(&self, capture: bool) -> u64 {
        if capture {
            self.hw.saturating_sub(self.appl)
        } else {
            (self.buffer + self.hw).saturating_sub(self.appl)
        }
    }

    fn layout(&self) -> Option<Layout> {
        let format = FORMATS.iter().find(|f| u64::from(f.0) == self.format)?.1;
        let channels = self.channels as u8;
        // ALSA's order: front, rear, center and LFE, side.
        let map: Vec<u8> = match channels {
            1 => vec![0],
            n @ 2..=8 => [1, 2, 5, 6, 3, 7, 10, 11][..usize::from(n)].to_vec(),
            n => default_map(n),
        };
        Layout::new(format, channels, self.rate as u32, &map)
    }

    /// The program's pointer after it moved it to `user`, given modulo the boundary.
    fn moved(&self, user: u64) -> u64 {
        let boundary = self.boundary();
        let forward = (user % boundary + boundary - self.appl % boundary) % boundary;
        if forward <= boundary / 2 {
            self.appl + forward
        } else {
            self.appl.saturating_sub(boundary - forward)
        }
    }
}

/// The bytes of `n` frames of the ring from `from`, interleaved.
fn take(ring: &RamNode, s: &State, from: u64, n: u64) -> Vec<u8> {
    let (width, frame) = (s.width(), s.frame());
    let mut out = vec![0; (n * frame) as usize];
    let mut done = 0;
    while done < n {
        let at = (from + done) % s.buffer;
        let run = (s.buffer - at).min(n - done);
        let to = &mut out[(done * frame) as usize..((done + run) * frame) as usize];
        if s.interleaved() {
            ring.read_at(at * frame, to);
        } else {
            let mut channel = vec![0; (run * width) as usize];
            for c in 0..s.channels {
                ring.read_at((c * s.buffer + at) * width, &mut channel);
                for (k, sample) in channel.chunks_exact(width as usize).enumerate() {
                    let start = k * frame as usize + (c * width) as usize;
                    to[start..start + width as usize].copy_from_slice(sample);
                }
            }
        }
        done += run;
    }
    out
}

/// Stores interleaved frames in the ring from `from`.
fn store(ring: &RamNode, s: &State, from: u64, data: &[u8]) {
    let (width, frame) = (s.width(), s.frame());
    let n = data.len() as u64 / frame;
    let mut done = 0;
    while done < n {
        let at = (from + done) % s.buffer;
        let run = (s.buffer - at).min(n - done);
        let part = &data[(done * frame) as usize..((done + run) * frame) as usize];
        // A full file system leaves the old samples.
        if s.interleaved() {
            let _ = ring.write_at(at * frame, part);
        } else {
            for c in 0..s.channels {
                let channel: Vec<u8> = part
                    .chunks_exact(frame as usize)
                    .flat_map(|f| &f[(c * width) as usize..((c + 1) * width) as usize])
                    .copied()
                    .collect();
                let _ = ring.write_at((c * s.buffer + at) * width, &channel);
            }
        }
        done += run;
    }
}

fn now(monotonic: u64) -> [u64; 2] {
    // CLOCK_REALTIME or CLOCK_MONOTONIC.
    let t = sys::clock(u64::from(monotonic != 0)).unwrap_or_default();
    [t.as_secs(), u64::from(t.subsec_nanos())]
}

impl Pcm {
    pub fn new(capture: bool) -> Pcm {
        Pcm {
            capture,
            state: RamNode::new(),
            ring: RamNode::new(),
            stream: new_stream(),
            owner: std::process::id(),
            lock: Mutex::new(()),
        }
    }

    fn load(&self) -> State {
        let mut b = [[0u8; 8]; WORDS];
        self.state.read_at(0, b.as_flattened_mut());
        State::of(b.map(u64::from_le_bytes))
    }

    fn save(&self, s: &State) {
        let _ = self
            .state
            .write_at(0, s.words().map(u64::to_le_bytes).as_flattened());
    }

    /// Runs `f` on the state, brought up to what Windows did meanwhile.
    fn with<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        let _t = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut s = self.load();
        self.advance(&mut s);
        let r = f(&mut s);
        self.save(&s);
        r
    }

    fn open_host(&self, s: &State) -> bool {
        let Some(layout) = s.layout() else {
            return false;
        };
        let (rate, buffer) = (s.rate as u32, s.buffer as u32);
        // Windows mixes in periods of 10 ms: a shorter buffer of the program would starve it.
        let frames = if self.capture {
            buffer.max(rate / 2)
        } else {
            buffer.max(rate / 25)
        };
        let words = [
            u32::from(self.capture) * CAPTURE,
            rate,
            s.channels as u32,
            layout.mask,
            frames,
        ];
        host(OPEN, self.stream, &words, &[]).is_some()
    }

    /// A request about the stream, opening it again if another process closed it.
    fn host(&self, s: &State, op: u8, data: &[u8]) -> Option<Vec<u8>> {
        host(op, self.stream, &[], data).or_else(|| {
            self.open_host(s).then_some(())?;
            host(op, self.stream, &[], data)
        })
    }

    /// Gives Windows what the program has written and it has room for, and learns how much it
    /// has played.
    fn push(&self, s: &mut State) {
        let Some(layout) = s.layout() else {
            return;
        };
        let gains = vec![1.0; s.channels as usize];
        loop {
            let n = s.appl.saturating_sub(s.pushed).min(s.rate / 5 + 1);
            let guest = take(&self.ring, s, s.pushed, n);
            let Some(reply) = self.host(s, WRITE, &layout.to_windows(&guest, &gains)) else {
                return;
            };
            let (written, padding) = (u64::from(le(&reply, 0)), u64::from(le(&reply, 4)));
            s.pushed += written;
            s.hw = s.hw.max(s.pushed.saturating_sub(padding));
            if written == 0 || s.pushed >= s.appl {
                return;
            }
        }
    }

    /// Moves what Windows recorded into the ring.
    fn pull(&self, s: &mut State) {
        let (Some(layout), Some(recorded)) = (s.layout(), self.host(s, READ, &[])) else {
            return;
        };
        let mut guest = Vec::new();
        layout.to_guest(&recorded, &vec![1.0; s.channels as usize], &mut guest);
        let frame = s.frame();
        let n = guest.len() as u64 / frame;
        let kept = n.min(s.buffer);
        store(
            &self.ring,
            s,
            s.hw + n - kept,
            &guest[((n - kept) * frame) as usize..],
        );
        s.hw += n;
    }

    /// Plays or records up to now, and stops a stream that ran out.
    fn advance(&self, s: &mut State) {
        match s.state {
            RUNNING if self.capture => {
                self.pull(s);
                let avail = s.avail(true);
                s.avail_max = s.avail_max.max(avail);
                if avail >= s.stop_threshold {
                    s.state = XRUN;
                    host(STOP, self.stream, &[], &[]);
                }
            }
            RUNNING => {
                self.push(s);
                if s.hw >= s.appl && s.avail(false) >= s.stop_threshold {
                    s.state = XRUN;
                }
            }
            DRAINING if !self.capture => {
                self.push(s);
                if s.hw >= s.appl {
                    s.state = SETUP;
                }
            }
            _ => {}
        }
    }

    fn start(&self, s: &mut State) -> Result<(), i64> {
        if s.state != PREPARED {
            return Err(-EBADFD);
        }
        if !self.capture && s.appl == s.pushed {
            return Err(-EPIPE);
        }
        s.state = RUNNING;
        s.triggered = 1;
        if self.capture {
            // What was recorded before is not part of it.
            self.host(s, RESET, &[]);
            self.host(s, START, &[]);
        } else {
            self.push(s);
        }
        Ok(())
    }

    fn silence(&self) {
        host(STOP, self.stream, &[], &[]);
        host(RESET, self.stream, &[], &[]);
    }

    fn prepare(&self, s: &mut State) -> Result<(), i64> {
        match s.state {
            OPEN_STATE => Err(-EBADFD),
            RUNNING => Err(-EBUSY),
            _ => {
                self.silence();
                (s.appl, s.hw, s.pushed, s.avail_max, s.triggered) = (0, 0, 0, 0, 0);
                s.state = PREPARED;
                Ok(())
            }
        }
    }

    fn drop_frames(&self, s: &mut State) -> Result<(), i64> {
        if s.state == OPEN_STATE {
            return Err(-EBADFD);
        }
        self.silence();
        s.state = SETUP;
        Ok(())
    }

    /// Waits for what was written to be played.
    fn drain(&self, without_wait: bool) -> Result<(), i64> {
        let done = self.with(|s| match s.state {
            OPEN_STATE => Some(Err(-EBADFD)),
            // Capture keeps what it recorded to be read.
            _ if self.capture => Some(self.drop_frames(s)),
            PREPARED if s.appl > s.pushed => {
                let started = self.start(s);
                s.state = DRAINING;
                started.err().map(Err)
            }
            RUNNING | PAUSED => {
                if s.state == PAUSED {
                    self.host(s, START, &[]);
                }
                s.state = DRAINING;
                None
            }
            DRAINING => None,
            XRUN | PREPARED => {
                s.state = SETUP;
                Some(Ok(()))
            }
            _ => Some(Ok(())),
        });
        if let Some(r) = done {
            return r;
        }
        loop {
            if self.with(|s| s.state != DRAINING) {
                return Ok(());
            }
            if without_wait {
                return Err(-EAGAIN);
            }
            if signals::delivery() || threads::dying() {
                return Err(-ERESTART);
            }
            signals::sleep_or(Duration::from_millis(5), &[]);
        }
    }

    /// Writes (or reads) `frames` frames from `data` (interleaved), waiting for room unless
    /// the descriptor does not wait; how many, or the error when none.
    fn transfer(&self, data: &mut [u8], without_wait: bool) -> Result<u64, i64> {
        let mut done = 0;
        loop {
            let step = self.with(|s| {
                let frame = s.frame().max(1);
                let frames = data.len() as u64 / frame;
                match s.state {
                    PREPARED if self.capture && frames >= s.start_threshold => self.start(s)?,
                    PREPARED | PAUSED => {}
                    RUNNING => {}
                    DRAINING if self.capture => {}
                    XRUN => return Err(-EPIPE),
                    _ => return Err(-EBADFD),
                }
                let n = s.avail(self.capture).min(frames - done);
                let part = &mut data[(done * frame) as usize..((done + n) * frame) as usize];
                if self.capture {
                    part.copy_from_slice(&take(&self.ring, s, s.appl, n));
                    s.appl += n;
                } else {
                    store(&self.ring, s, s.appl, part);
                    s.appl += n;
                    if s.state == PREPARED && s.appl - s.hw >= s.start_threshold {
                        self.start(s)?;
                    } else if s.state == RUNNING {
                        self.push(s);
                    }
                }
                done += n;
                Ok(done == frames)
            });
            match step {
                Ok(true) => return Ok(done),
                Err(e) if done == 0 => return Err(e),
                Err(_) => return Ok(done),
                Ok(false) => {}
            }
            let interrupted = signals::delivery() || threads::dying();
            if without_wait || interrupted {
                return match done {
                    0 if interrupted => Err(-ERESTART),
                    0 => Err(-EAGAIN),
                    _ => Ok(done),
                };
            }
            signals::sleep_or(Duration::from_millis(2), &[]);
        }
    }

    /// `write` or `read` on the descriptor: interleaved frames.
    pub fn read_write(&self, data: &mut [u8], without_wait: bool) -> i64 {
        let frame = self.with(|s| if s.state == OPEN_STATE { 0 } else { s.frame() });
        if frame == 0 {
            return -EBADFD;
        }
        if !(data.len() as u64).is_multiple_of(frame) {
            return -EINVAL;
        }
        match self.transfer(data, without_wait) {
            Ok(n) => (n * frame) as i64,
            Err(e) => e,
        }
    }

    /// (can read, can write) for `poll`.
    pub fn ready(&self) -> (bool, bool) {
        let ready = self.with(|s| match s.state {
            PREPARED | RUNNING | PAUSED => s.avail(self.capture) >= s.avail_min.max(1),
            DRAINING => self.capture && s.avail(true) > 0,
            // The next call says what happened.
            _ => true,
        });
        (ready && self.capture, ready && !self.capture)
    }

    /// `WRITEI`, `READI` and their non-interleaved kin: `struct snd_xferi` (or `xfern`).
    fn xfer(&self, arg: u64, separate: bool, without_wait: bool) -> Result<(), i64> {
        let s = self.with(|s| *s);
        if s.state == OPEN_STATE {
            return Err(-EBADFD);
        }
        // SAFETY: the guest's structure of result, buffer (or buffers) and frames.
        let (buffer, frames) = unsafe { (mem::read(arg + 8, 8), mem::read(arg + 16, 8)) };
        let (width, frame) = (s.width(), s.frame());
        let bytes = frames
            .min(1 << 22)
            .checked_mul(frame)
            .filter(|&b| b <= 1 << 26)
            .ok_or(-EINVAL)? as usize;
        let mut data = vec![0; bytes];
        let pointers: Vec<u64> = if separate {
            // SAFETY: one pointer for each channel.
            (0..s.channels)
                .map(|c| unsafe { mem::read(buffer + c * 8, 8) })
                .collect()
        } else {
            Vec::new()
        };
        if !self.capture {
            if separate {
                for (c, &from) in pointers.iter().enumerate() {
                    // SAFETY: the channel's buffer of `frames` samples.
                    let channel =
                        unsafe { mem::slice_mut(from, bytes / s.channels.max(1) as usize) };
                    for (k, sample) in channel.chunks_exact(width as usize).enumerate() {
                        let at = k * frame as usize + c * width as usize;
                        data[at..at + width as usize].copy_from_slice(sample);
                    }
                }
            } else {
                // SAFETY: the program's buffer of `frames` frames.
                data.copy_from_slice(unsafe { mem::slice_mut(buffer, bytes) });
            }
        }
        let result = self.transfer(&mut data, without_wait);
        if let (true, Ok(n)) = (self.capture, result) {
            let got = (n * frame) as usize;
            if separate {
                for (c, &to) in pointers.iter().enumerate() {
                    // SAFETY: the channel's buffer of `frames` samples.
                    let channel = unsafe { mem::slice_mut(to, got / s.channels.max(1) as usize) };
                    for (k, sample) in channel.chunks_exact_mut(width as usize).enumerate() {
                        let at = k * frame as usize + c * width as usize;
                        sample.copy_from_slice(&data[at..at + width as usize]);
                    }
                }
            } else {
                // SAFETY: the program's buffer of `frames` frames.
                unsafe { mem::slice_mut(buffer, got) }.copy_from_slice(&data[..got]);
            }
        }
        // SAFETY: the result field.
        unsafe { mem::write(arg, 8, result.map_or_else(|e| e, |n| n as i64) as u64) };
        result.map(drop)
    }

    fn hw_params(&self, arg: u64, set: bool) -> Result<(), i64> {
        // SAFETY: the guest's `struct snd_pcm_hw_params`.
        let guest = unsafe { mem::slice_mut(arg, SIZE) };
        let mut raw: [u8; SIZE] = guest.try_into().map_err(|_| -EFAULT)?;
        let mut params = Params::read(&raw);
        let fits = if set {
            params.choose()
        } else {
            params.refine()
        };
        params.write(&mut raw);
        guest.copy_from_slice(&raw);
        if !fits {
            return Err(-EINVAL);
        }
        if !set {
            return Ok(());
        }
        let (access, format, channels, rate, period, buffer) = params.chosen();
        self.with(|s| {
            if !matches!(s.state, OPEN_STATE | SETUP | PREPARED) {
                return Err(-EBADFD);
            }
            *s = State {
                state: SETUP,
                access: access.into(),
                format: format.into(),
                channels: channels.into(),
                rate: rate.into(),
                period: period.into(),
                buffer: buffer.into(),
                avail_min: period.into(),
                start_threshold: 1,
                stop_threshold: buffer.into(),
                ..State::default()
            };
            let length = s.buffer * s.frame();
            self.ring
                .set_len(length.next_multiple_of(4096))
                .map_err(|_| -ENOMEM)?;
            host(CLOSE, self.stream, &[], &[]);
            // The kernel fails here too when there is no device to play or record.
            self.open_host(s).then_some(()).ok_or(-EIO)
        })
    }

    fn sw_params(&self, arg: u64) -> Result<(), i64> {
        // SAFETY: the guest's `struct snd_pcm_sw_params`.
        let get = |at: u64, width: usize| unsafe { mem::read(arg + at, width) };
        let (mode, avail_min, start, stop) = (get(0, 4), get(16, 8), get(32, 8), get(40, 8));
        let monotonic = get(76, 4);
        self.with(|s| {
            if s.state == OPEN_STATE {
                return Err(-EBADFD);
            }
            if mode > 1 || avail_min == 0 {
                return Err(-EINVAL);
            }
            (s.avail_min, s.start_threshold, s.stop_threshold) = (avail_min, start, stop);
            s.monotonic = monotonic;
            // SAFETY: the boundary field of the same structure.
            unsafe { mem::write(arg + 64, 8, s.boundary()) };
            Ok(())
        })
    }

    /// `struct snd_pcm_status`.
    fn status(&self, arg: u64) {
        let capture = self.capture;
        self.with(|s| {
            let mut raw = [0u8; 152];
            let [seconds, nanoseconds] = now(s.monotonic);
            let queued = if capture {
                s.avail(true)
            } else {
                s.appl.saturating_sub(s.hw)
            };
            let boundary = s.boundary();
            let words = [
                (0, s.state),
                (24, seconds),
                (32, nanoseconds),
                (40, s.appl % boundary),
                (48, s.hw % boundary),
                (56, queued),
                (64, if s.buffer == 0 { 0 } else { s.avail(capture) }),
                (72, s.avail_max),
                (96, seconds),
                (104, nanoseconds),
            ];
            for (at, v) in words {
                raw[at..at + 8].copy_from_slice(&v.to_le_bytes());
            }
            if s.triggered != 0 {
                raw[8..16].copy_from_slice(&seconds.to_le_bytes());
            }
            // SAFETY: the guest's structure.
            unsafe { mem::slice_mut(arg, raw.len()) }.copy_from_slice(&raw);
        });
    }

    /// `struct snd_pcm_sync_ptr`: the pointers, for programs that cannot map them.
    fn sync_ptr(&self, arg: u64) {
        const APPL: u64 = 2;
        const AVAIL_MIN: u64 = 4;
        // SAFETY: the guest's structure: flags, the status at 8 and the control at 72.
        let (flags, appl, avail_min) = unsafe {
            (
                mem::read(arg, 4),
                mem::read(arg + 72, 8),
                mem::read(arg + 80, 8),
            )
        };
        self.with(|s| {
            if flags & APPL == 0 && s.buffer != 0 {
                s.appl = s.moved(appl);
                self.advance(s);
            }
            if flags & AVAIL_MIN == 0 && avail_min != 0 {
                s.avail_min = avail_min;
            }
            let [seconds, nanoseconds] = now(s.monotonic);
            let boundary = s.boundary();
            let words = [
                (8, 4, s.state),
                (16, 8, s.hw % boundary),
                (24, 8, seconds),
                (32, 8, nanoseconds),
                (40, 4, 0),
                (48, 8, seconds),
                (56, 8, nanoseconds),
                (72, 8, s.appl % boundary),
                (80, 8, s.avail_min),
            ];
            for (at, width, v) in words {
                // SAFETY: fields of the same structure.
                unsafe { mem::write(arg + at, width, v) };
            }
        });
    }

    /// `REWIND` and `FORWARD`: moves the program's pointer; how far it went.
    fn skip(&self, arg: u64, back: bool) -> Result<(), i64> {
        // SAFETY: the guest's `snd_pcm_uframes_t`.
        let wanted = unsafe { mem::read(arg, 8) };
        self.with(|s| {
            match s.state {
                PREPARED | RUNNING | PAUSED => {}
                XRUN => return Err(-EPIPE),
                _ => return Err(-EBADFD),
            }
            let n = if back && self.capture {
                wanted.min(s.buffer.saturating_sub(s.avail(true)).min(s.appl))
            } else if back {
                // What Windows already has cannot be taken back.
                wanted.min(s.appl.saturating_sub(s.pushed))
            } else {
                wanted.min(s.avail(self.capture))
            };
            if back {
                s.appl -= n;
            } else {
                s.appl += n;
            }
            // SAFETY: the same field.
            unsafe { mem::write(arg, 8, n) };
            Ok(())
        })
    }

    fn info(&self, arg: u64) {
        super::pcm_info(arg, self.capture);
    }

    pub fn ioctl(&self, nr: u64, arg: u64, without_wait: bool) -> i64 {
        let needs_argument = !matches!(
            nr,
            HW_FREE
                | HWSYNC
                | PREPARE
                | RESET_POINTERS
                | START_STREAM
                | DROP
                | DRAIN
                | PAUSE
                | RESUME
                | XRUN_NOW
        );
        if needs_argument && arg == 0 {
            return -EFAULT;
        }
        // SAFETY: the guest's integer or long, by the command.
        let put = |width: usize, v: u64| unsafe { mem::write(arg, width, v) };
        let result = match nr {
            PVERSION => {
                put(4, PROTOCOL.into());
                Ok(())
            }
            INFO => {
                self.info(arg);
                Ok(())
            }
            TSTAMP | TTSTAMP | USER_PVERSION => Ok(()),
            HW_REFINE => self.hw_params(arg, false),
            HW_PARAMS => self.hw_params(arg, true),
            HW_FREE => self.with(|s| {
                if !matches!(s.state, SETUP | PREPARED) {
                    return Err(-EBADFD);
                }
                s.state = OPEN_STATE;
                host(CLOSE, self.stream, &[], &[]);
                Ok(())
            }),
            SW_PARAMS => self.sw_params(arg),
            STATUS | STATUS_EXT => {
                self.status(arg);
                Ok(())
            }
            DELAY => self.with(|s| match s.state {
                PREPARED | RUNNING | PAUSED | DRAINING => {
                    let delay = if self.capture {
                        s.avail(true)
                    } else {
                        s.appl.saturating_sub(s.hw)
                    };
                    put(8, delay);
                    Ok(())
                }
                XRUN => Err(-EPIPE),
                _ => Err(-EBADFD),
            }),
            HWSYNC => self.with(|s| match s.state {
                PREPARED | RUNNING | PAUSED | DRAINING => Ok(()),
                XRUN => Err(-EPIPE),
                _ => Err(-EBADFD),
            }),
            SYNC_PTR => {
                self.sync_ptr(arg);
                Ok(())
            }
            CHANNEL_INFO => self.with(|s| {
                // SAFETY: `struct snd_pcm_channel_info`: channel, offset, first bit, step.
                let channel = unsafe { mem::read(arg, 4) };
                if s.state == OPEN_STATE || channel >= s.channels {
                    return Err(-EINVAL);
                }
                let bits = s.width() * 8;
                let (first, step) = if s.interleaved() {
                    (channel * bits, s.channels * bits)
                } else {
                    (channel * s.buffer * bits, bits)
                };
                // SAFETY: the fields of the same structure.
                unsafe {
                    mem::write(arg + 8, 8, 0);
                    mem::write(arg + 16, 4, first);
                    mem::write(arg + 20, 4, step);
                }
                Ok(())
            }),
            PREPARE => self.with(|s| self.prepare(s)),
            RESET_POINTERS => self.with(|s| {
                if !matches!(s.state, PREPARED | RUNNING | PAUSED) {
                    return Err(-EBADFD);
                }
                host(RESET, self.stream, &[], &[]);
                s.appl = s.hw;
                s.pushed = s.hw;
                Ok(())
            }),
            START_STREAM => self.with(|s| self.start(s)),
            DROP => self.with(|s| self.drop_frames(s)),
            DRAIN => self.drain(without_wait),
            PAUSE => self.with(|s| match (arg as u32, s.state) {
                (1.., RUNNING) => {
                    self.host(s, STOP, &[]);
                    s.state = PAUSED;
                    Ok(())
                }
                (0, PAUSED) => {
                    s.state = RUNNING;
                    self.host(s, START, &[]);
                    Ok(())
                }
                _ => Err(-EBADFD),
            }),
            REWIND => self.skip(arg, true),
            FORWARD => self.skip(arg, false),
            // Nothing suspends the card.
            RESUME => Err(-ENOSYS),
            XRUN_NOW => self.with(|s| {
                if !matches!(s.state, RUNNING | DRAINING) {
                    return Err(-EBADFD);
                }
                s.state = XRUN;
                self.silence();
                Ok(())
            }),
            WRITEI | WRITEN if !self.capture => self.xfer(arg, nr == WRITEN, without_wait),
            READI | READN if self.capture => self.xfer(arg, nr == READN, without_wait),
            _ => Err(-ENOTTY),
        };
        result.map_or_else(|e| e, |()| 0)
    }
}

impl Drop for Pcm {
    fn drop(&mut self) {
        if self.owner == std::process::id() {
            host(CLOSE, self.stream, &[], &[]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::pcm as samples;
    use super::*;

    #[test]
    fn every_format_has_its_conversion() {
        for (_, pulse, bits, _) in FORMATS {
            assert_eq!(samples::size(pulse), Some(bits as usize / 8), "{pulse}");
        }
    }

    #[test]
    fn a_pointer_moves_within_the_boundary() {
        let s = State {
            buffer: 1000,
            appl: 1500,
            ..State::default()
        };
        assert_eq!(s.moved(1600), 1600);
        assert_eq!(s.moved(1400), 1400);
        assert_eq!(s.boundary() % 1000, 0);
    }
}
