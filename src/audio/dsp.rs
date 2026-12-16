//! Channel conversion and resampling inside the sound server. Positions are PulseAudio's.

use std::collections::VecDeque;

const MONO: u8 = 0;

/// Left (1), right (2) or neither (0).
fn side(position: u8) -> u8 {
    match position {
        1 | 5 | 8 | 10 => 1,
        2 | 6 | 9 | 11 => 2,
        _ => 0,
    }
}

/// The gain of each input channel in each output channel, one row per output.
fn matrix(from: &[u8], to: &[u8]) -> Vec<f32> {
    let mut m = vec![0.0; from.len() * to.len()];
    for (o, &out) in to.iter().enumerate() {
        let row = &mut m[o * from.len()..][..from.len()];
        let inputs: Vec<usize> = if out == MONO {
            (0..from.len()).collect()
        } else if from.len() == 1 {
            vec![0]
        } else {
            // Its own channel, and those the output has no place for that sound on its side.
            from.iter()
                .enumerate()
                .filter(|&(_, &p)| {
                    p == out
                        || (side(out) != 0
                            && !to.contains(&p)
                            && (side(p) == side(out) || side(p) == 0))
                })
                .map(|(i, _)| i)
                .collect()
        };
        for &i in &inputs {
            row[i] = 1.0 / inputs.len() as f32;
        }
    }
    m
}

/// Frames of one layout and rate made into another's, through a queue.
pub struct Conv {
    matrix: Vec<f32>,
    from: usize,
    to: usize,
    /// Input frames for each output frame.
    step: f64,
    phase: f64,
    queue: VecDeque<f32>,
    peaks: bool,
}

impl Conv {
    pub fn new(from: &[u8], from_rate: u32, to: &[u8], to_rate: u32) -> Conv {
        Conv {
            matrix: matrix(from, to),
            from: from.len().max(1),
            to: to.len().max(1),
            step: f64::from(from_rate) / f64::from(to_rate.max(1)),
            phase: 0.0,
            queue: VecDeque::new(),
            peaks: false,
        }
    }

    /// Each output frame is the loudest of the input frames it stands for, not one of them.
    pub fn peaks(mut self) -> Conv {
        self.peaks = true;
        self
    }

    pub fn push(&mut self, frames: &[f32]) {
        for frame in frames.chunks_exact(self.from) {
            for row in self.matrix.chunks_exact(self.from) {
                self.queue
                    .push_back(row.iter().zip(frame).map(|(g, v)| g * v).sum());
            }
        }
    }

    /// Output-layout frames of silence, ahead of what comes.
    pub fn silence(&mut self, frames: usize) {
        self.queue.resize(self.queue.len() + frames * self.to, 0.0);
    }

    fn queued(&self) -> usize {
        self.queue.len() / self.to
    }

    /// Input frames still missing to produce `n`.
    pub fn wanted(&self, n: usize) -> usize {
        if n == 0 {
            return 0;
        }
        let last = self.phase + (n - 1) as f64 * self.step;
        let need = last as usize + 1 + usize::from(last.fract() > 1e-9);
        need.saturating_sub(self.queued())
    }

    /// Adds up to `into.len()` samples of output to `into`; the frames produced.
    pub fn mix(&mut self, into: &mut [f32]) -> usize {
        let mut produced = 0;
        for frame in into.chunks_exact_mut(self.to) {
            let at = self.phase as usize;
            let part = self.phase.fract();
            let next = at + usize::from(part > 1e-9);
            if next >= self.queued() {
                break;
            }
            if self.peaks {
                let end = ((self.phase + self.step) as usize).max(at + 1);
                if end > self.queued() {
                    break;
                }
                for (c, v) in frame.iter_mut().enumerate() {
                    let window = (at..end).map(|k| self.queue[k * self.to + c].abs());
                    *v += window.fold(0.0, f32::max);
                }
                self.phase += self.step;
                produced += 1;
                continue;
            }
            for (c, v) in frame.iter_mut().enumerate() {
                let a = self.queue[at * self.to + c];
                let b = self.queue[next * self.to + c];
                *v += a + (b - a) * part as f32;
            }
            self.phase += self.step;
            produced += 1;
        }
        let used = (self.phase as usize).min(self.queued());
        self.queue.drain(..used * self.to);
        self.phase -= used as f64;
        produced
    }

    /// Everything that can be produced now.
    pub fn drain(&mut self) -> Vec<f32> {
        let n = ((self.queued() as f64 - self.phase) / self.step)
            .ceil()
            .max(0.0) as usize;
        let mut out = vec![0.0; n * self.to];
        let made = self.mix(&mut out);
        out.truncate(made * self.to);
        out
    }

    /// Drops the oldest frames beyond `frames`.
    pub fn limit(&mut self, frames: usize) {
        let extra = self.queued().saturating_sub(frames);
        self.queue.drain(..extra * self.to);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channels_are_mixed_by_side() {
        assert_eq!(matrix(&[1, 2], &[1, 2]), [1.0, 0.0, 0.0, 1.0]);
        assert_eq!(matrix(&[0], &[1, 2]), [1.0, 1.0]);
        assert_eq!(matrix(&[1, 2], &[0]), [0.5, 0.5]);
        // Front left, front right, centre.
        assert_eq!(matrix(&[1, 2, 3], &[1, 2]), [0.5, 0.0, 0.5, 0.0, 0.5, 0.5]);
    }

    #[test]
    fn half_the_rate_takes_every_other_frame() {
        let mut c = Conv::new(&[0], 48_000, &[0], 24_000);
        c.push(&[1.0, 2.0, 3.0, 4.0]);
        assert_eq!(c.drain(), [1.0, 3.0]);
        let mut c = Conv::new(&[0], 1, &[0], 2);
        c.push(&[0.0, 1.0]);
        assert_eq!(c.drain(), [0.0, 0.5, 1.0]);
    }
}
