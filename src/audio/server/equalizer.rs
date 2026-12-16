//! The filter of `module-equalizer-sink`: a gain for each frequency and each channel, applied by
//! overlapping transforms. Its settings have the meaning PulseAudio gives them on D-Bus.

use crate::audio::aec::{C, transform, twiddles};

/// Samples of a transform; half of it is the delay of the filter.
const SIZE: usize = 4096;
const HALF: usize = SIZE / 2;

/// What one channel is multiplied by.
#[derive(Clone, PartialEq)]
pub struct Curve {
    /// One gain for each of the bins PulseAudio's filter has.
    pub gains: Vec<f64>,
    pub preamp: f64,
}

impl Curve {
    pub fn flat(bins: usize) -> Curve {
        Curve {
            gains: vec![1.0; bins],
            preamp: 1.0,
        }
    }

    /// The gains along the straight lines between the points; `None` if they are not points of
    /// this filter, from its first bin to its last.
    pub fn seeded(bins: usize, xs: &[u32], ys: &[f64], preamp: f64) -> Option<Curve> {
        let last = bins.checked_sub(1)? as u32;
        if xs.len() != ys.len()
            || xs.first() != Some(&0)
            || xs.last() != Some(&last)
            || !xs.is_sorted_by(|a, b| a < b)
            || !ys.iter().all(|y| y.is_finite())
        {
            return None;
        }
        let mut curve = Curve::flat(bins);
        curve.preamp = preamp;
        for (x, y) in xs.windows(2).zip(ys.windows(2)) {
            for i in x[0]..=x[1] {
                let share = f64::from(i - x[0]) / f64::from(x[1] - x[0]);
                curve.gains[i as usize] = y[0] + (y[1] - y[0]) * share;
            }
        }
        Some(curve)
    }
}

struct Channel {
    curve: Curve,
    input: Vec<f32>,
    /// The second half of the last transform, to be added to the next.
    tail: Vec<f32>,
}

pub struct Equalizer {
    pub rate: u32,
    channels: Vec<Channel>,
    roots: Vec<C>,
    out: std::collections::VecDeque<f32>,
}

impl Equalizer {
    /// The bins of the filter PulseAudio makes for a sink of this rate.
    pub fn bins_at(rate: u32) -> usize {
        rate.next_power_of_two() as usize / 2 + 1
    }

    pub fn new(channels: usize, rate: u32) -> Equalizer {
        let channel = || Channel {
            curve: Curve::flat(Self::bins_at(rate)),
            input: Vec::new(),
            tail: vec![0.0; HALF],
        };
        Equalizer {
            rate,
            channels: (0..channels).map(|_| channel()).collect(),
            roots: twiddles(SIZE),
            out: std::iter::repeat_n(0.0, HALF * channels).collect(),
        }
    }

    pub fn channels(&self) -> usize {
        self.channels.len()
    }

    /// The curve of a channel; `channels()` stands for all of them, and reads the first.
    pub fn curve(&self, channel: u32) -> Option<&Curve> {
        let channel = channel as usize;
        let at = if channel == self.channels.len() {
            0
        } else {
            channel
        };
        self.channels.get(at).map(|c| &c.curve)
    }

    pub fn set(&mut self, channel: u32, curve: &Curve) -> bool {
        let channel = channel as usize;
        if curve.gains.len() != Self::bins_at(self.rate) || channel > self.channels.len() {
            return false;
        }
        let all = channel == self.channels.len();
        for (i, c) in self.channels.iter_mut().enumerate() {
            if all || i == channel {
                c.curve = curve.clone();
            }
        }
        true
    }

    pub fn process(&mut self, block: &[f32]) -> Vec<f32> {
        let width = self.channels.len();
        for frame in block.chunks_exact(width) {
            for (channel, &v) in self.channels.iter_mut().zip(frame) {
                channel.input.push(v);
            }
        }
        while self.channels[0].input.len() >= SIZE {
            let mut done = vec![0.0; HALF * width];
            for (c, channel) in self.channels.iter_mut().enumerate() {
                // A periodic Hann window: halves overlapped add to one.
                let mut spectrum: Vec<C> = channel.input[..SIZE]
                    .iter()
                    .enumerate()
                    .map(|(i, &v)| {
                        let turn = std::f32::consts::TAU * i as f32 / SIZE as f32;
                        C(v * (0.5 - 0.5 * turn.cos()), 0.0)
                    })
                    .collect();
                transform(&mut spectrum, &self.roots, false);
                let bins = channel.curve.gains.len() - 1;
                for (i, v) in spectrum.iter_mut().enumerate() {
                    let k = i.min(SIZE - i);
                    let gain = channel.curve.gains[k * bins / HALF] * channel.curve.preamp;
                    *v = C(v.0 * gain as f32, v.1 * gain as f32);
                }
                transform(&mut spectrum, &self.roots, true);
                for i in 0..HALF {
                    done[i * width + c] = channel.tail[i] + spectrum[i].0;
                    channel.tail[i] = spectrum[HALF + i].0;
                }
                channel.input.drain(..HALF);
            }
            self.out.extend(done);
        }
        let have = self.out.len().min(block.len());
        let mut out: Vec<f32> = self.out.drain(..have).collect();
        out.resize(block.len(), 0.0);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flat_filter_only_delays_and_gains_scale() {
        let mut e = Equalizer::new(1, 48_000);
        let block = vec![0.5; SIZE * 3];
        let out = e.process(&block);
        assert!((out[SIZE * 2] - 0.5).abs() < 1e-4, "{}", out[SIZE * 2]);
        let bins = Equalizer::bins_at(48_000);
        assert_eq!(bins, 32_769);
        let half = Curve::seeded(bins, &[0, 32_768], &[0.5, 0.5], 1.0).unwrap();
        assert!(e.set(1, &half));
        let out = e.process(&block);
        assert!((out[SIZE * 2] - 0.25).abs() < 1e-4, "{}", out[SIZE * 2]);
        assert!(Curve::seeded(bins, &[0, 5], &[1.0, 1.0], 1.0).is_none());
    }
}
