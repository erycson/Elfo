//! The echo canceller of `module-echo-cancel`: an adaptive filter that learns how what is played
//! comes back into the microphone and takes it away (partitioned block frequency-domain NLMS).

use std::collections::VecDeque;

/// Samples of a block; what comes out is this much behind.
const BLOCK: usize = 512;
const SIZE: usize = 2 * BLOCK;
/// Blocks of echo the filter reaches back: a third of a second at 48 kHz.
const PARTS: usize = 32;
const STEP: f32 = 1.0;

#[derive(Clone, Copy, Default)]
pub struct C(pub f32, pub f32);

impl C {
    fn add(self, o: C) -> C {
        C(self.0 + o.0, self.1 + o.1)
    }
    fn sub(self, o: C) -> C {
        C(self.0 - o.0, self.1 - o.1)
    }
    fn mul(self, o: C) -> C {
        C(self.0 * o.0 - self.1 * o.1, self.0 * o.1 + self.1 * o.0)
    }
    fn conj(self) -> C {
        C(self.0, -self.1)
    }
    fn power(self) -> f32 {
        self.0 * self.0 + self.1 * self.1
    }
}

/// The roots of unity of a transform of `size` values.
pub fn twiddles(size: usize) -> Vec<C> {
    (0..size / 2)
        .map(|k| {
            let (sin, cos) = (-std::f32::consts::TAU * k as f32 / size as f32).sin_cos();
            C(cos, sin)
        })
        .collect()
}

/// Radix-2 transform in place of as many values as `roots` is half of; the inverse divides by
/// that number.
pub fn transform(a: &mut [C], roots: &[C], inverse: bool) {
    let n = a.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            a.swap(i, j);
        }
    }
    let mut length = 2;
    while length <= n {
        for start in (0..n).step_by(length) {
            for k in 0..length / 2 {
                let root = roots[k * (n / length)];
                let root = if inverse { root.conj() } else { root };
                let (even, odd) = (a[start + k], a[start + k + length / 2].mul(root));
                a[start + k] = even.add(odd);
                a[start + k + length / 2] = even.sub(odd);
            }
        }
        length <<= 1;
    }
    if inverse {
        for v in a {
            *v = C(v.0 / n as f32, v.1 / n as f32);
        }
    }
}

fn spectrum(samples: &[f32], roots: &[C]) -> Vec<C> {
    let mut a: Vec<C> = samples.iter().map(|&v| C(v, 0.0)).collect();
    transform(&mut a, roots, false);
    a
}

/// The filter of one microphone channel.
struct Filter {
    weights: Vec<Vec<C>>,
}

pub struct Canceller {
    channels: usize,
    roots: Vec<C>,
    /// The part of the filters to be cut to its length in this block, one at a time.
    part: usize,
    filters: Vec<Filter>,
    /// Spectra of the last blocks played, the newest first.
    played: VecDeque<Vec<C>>,
    previous: Vec<f32>,
    /// Power of what was played, for each frequency.
    power: Vec<f32>,
    reference: VecDeque<f32>,
    microphone: VecDeque<f32>,
    out: VecDeque<f32>,
}

impl Canceller {
    pub fn new(channels: usize) -> Canceller {
        let filter = || Filter {
            weights: vec![vec![C::default(); SIZE]; PARTS],
        };
        Canceller {
            channels,
            roots: twiddles(SIZE),
            part: 0,
            filters: (0..channels).map(|_| filter()).collect(),
            played: std::iter::repeat_with(|| vec![C::default(); SIZE])
                .take(PARTS)
                .collect(),
            previous: vec![0.0; BLOCK],
            power: vec![0.0; SIZE],
            reference: VecDeque::new(),
            microphone: VecDeque::new(),
            out: std::iter::repeat_n(0.0, BLOCK * channels).collect(),
        }
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Replaces what the microphone heard with what is left once the echo of `reference` (one
    /// channel, as many frames) is taken away.
    pub fn process(&mut self, microphone: &mut [f32], reference: &[f32]) {
        self.microphone.extend(microphone.iter().copied());
        self.reference.extend(reference.iter().copied());
        while self.reference.len() >= BLOCK && self.microphone.len() >= BLOCK * self.channels {
            self.block();
        }
        for v in microphone {
            *v = self.out.pop_front().unwrap_or(0.0);
        }
    }

    fn block(&mut self) {
        let fresh: Vec<f32> = self.reference.drain(..BLOCK).collect();
        let mut both = std::mem::replace(&mut self.previous, fresh.clone());
        both.extend(&fresh);
        self.played.pop_back();
        self.played.push_front(spectrum(&both, &self.roots));
        for (k, p) in self.power.iter_mut().enumerate() {
            let now: f32 = self.played.iter().map(|x| x[k].power()).sum();
            // A slow fall keeps the step small just after a loud sound.
            *p = now.max(0.9 * *p);
        }
        let near: Vec<f32> = self.microphone.drain(..BLOCK * self.channels).collect();
        let mut left = vec![0.0; near.len()];
        for (c, filter) in self.filters.iter_mut().enumerate() {
            let mut echo = vec![C::default(); SIZE];
            for (weights, x) in filter.weights.iter().zip(&self.played) {
                for ((e, w), x) in echo.iter_mut().zip(weights).zip(x) {
                    *e = e.add(w.mul(*x));
                }
            }
            transform(&mut echo, &self.roots, true);
            let mut error = vec![0.0; SIZE];
            let (mut heard, mut rest) = (0.0, 0.0);
            for k in 0..BLOCK {
                let d = near[k * self.channels + c];
                let e = d - echo[BLOCK + k].0;
                error[BLOCK + k] = e;
                (heard, rest) = (heard + d * d, rest + e * e);
                left[k * self.channels + c] = e;
            }
            // A filter that makes things worse is not used.
            if rest > 2.0 * heard {
                for k in 0..BLOCK {
                    left[k * self.channels + c] = near[k * self.channels + c];
                }
            }
            let error = spectrum(&error, &self.roots);
            for (weights, x) in filter.weights.iter_mut().zip(&self.played) {
                let bins = weights.iter_mut().zip(x).zip(&error).zip(&self.power);
                for (((w, x), e), &p) in bins {
                    let g = x.conj().mul(*e);
                    let step = STEP / (p + 1e-3);
                    *w = w.add(C(g.0 * step, g.1 * step));
                }
            }
            // Only the first half is a filter; the rest would wrap around.
            let weights = &mut filter.weights[self.part];
            transform(weights, &self.roots, true);
            weights[BLOCK..].fill(C::default());
            transform(weights, &self.roots, false);
        }
        self.part = (self.part + 1) % PARTS;
        self.out.extend(left);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_echo_is_learnt_and_taken_away() {
        let mut seed = 1u32;
        let mut noise = move || {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (seed >> 16) as f32 / 32768.0 - 1.0
        };
        let played: Vec<f32> = (0..BLOCK * 200).map(|_| noise() * 0.5).collect();
        // It comes back 1,500 samples later, weaker.
        let heard: Vec<f32> = (0..played.len())
            .map(|i| {
                if i < 1500 {
                    0.0
                } else {
                    played[i - 1500] * 0.4
                }
            })
            .collect();
        let mut canceller = Canceller::new(1);
        let mut out = heard.clone();
        for (mic, reference) in out.chunks_mut(480).zip(played.chunks(480)) {
            canceller.process(mic, reference);
        }
        let power = |v: &[f32]| v.iter().map(|x| x * x).sum::<f32>();
        let tail = BLOCK * 180..;
        assert!(power(&out[tail.clone()]) < power(&heard[tail]) / 100.0);
    }
}
