//! YIN pitch detector (de Cheveigné & Kawahara, 2002): difference function, cumulative
//! mean normalisation, absolute threshold, parabolic interpolation.

/// Lowest pitch detected, Hz: a bass voice's low E is 82 Hz.
pub const MIN_HZ: f32 = 80.0;
/// Highest pitch detected, Hz: past a soprano's high C (1047 Hz) is whistle register.
pub const MAX_HZ: f32 = 1_100.0;
/// Dips of the normalised difference below this are periodic. 0.1–0.15 in the paper.
const THRESHOLD: f32 = 0.15;
/// RMS below this (-60 dBFS) is silence, not a voice.
const SILENCE: f32 = 1e-3;

pub struct Detector {
    ring: Vec<f32>, // the latest 2 * max_lag samples
    pos: usize,     // where the next sample goes, so also the oldest
    window: Vec<f32>,
    diff: Vec<f32>, // normalised difference by lag
    min_lag: usize,
    max_lag: usize,
}

impl Detector {
    pub fn new(sample_rate: u32) -> Self {
        let max_lag = (sample_rate as f32 / MIN_HZ).ceil() as usize;
        Self {
            ring: vec![0.0; 2 * max_lag],
            pos: 0,
            window: vec![0.0; 2 * max_lag],
            diff: vec![0.0; max_lag + 1],
            min_lag: (sample_rate as f32 / MAX_HZ).floor() as usize,
            max_lag,
        }
    }

    /// The longest period detected, samples.
    pub fn max_period(&self) -> usize {
        self.max_lag
    }

    pub fn push(&mut self, x: f32) {
        self.ring[self.pos] = x;
        self.pos = (self.pos + 1) % self.ring.len();
    }

    /// The period of the latest samples, in samples, or `None` if they are silent or not
    /// periodic (a consonant, a breath, noise).
    pub fn detect(&mut self) -> Option<f32> {
        let (newer, older) = self.ring.split_at(self.pos);
        self.window[..older.len()].copy_from_slice(older);
        self.window[older.len()..].copy_from_slice(newer);
        let x = &self.window;
        let mean_square = x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32;
        if mean_square < SILENCE * SILENCE {
            return None;
        }

        let w = self.max_lag; // integration window
        self.diff[0] = 1.0;
        let mut running = 0.0;
        for lag in 1..=self.max_lag {
            let d = squared_difference(&x[..w], &x[lag..lag + w]);
            running += d;
            self.diff[lag] = if running > 0.0 {
                d * lag as f32 / running
            } else {
                1.0
            };
        }

        // The first dip below the threshold, followed down to its minimum: the first
        // rather than the deepest, so a period's multiples don't win.
        let mut lag = (self.min_lag..self.max_lag).find(|&l| self.diff[l] < THRESHOLD)?;
        while lag + 1 < self.max_lag && self.diff[lag + 1] < self.diff[lag] {
            lag += 1;
        }
        let (a, b, c) = (self.diff[lag - 1], self.diff[lag], self.diff[lag + 1]);
        let curvature = a - 2.0 * b + c;
        let offset = if curvature > f32::EPSILON {
            (0.5 * (a - c) / curvature).clamp(-0.5, 0.5)
        } else {
            0.0
        };
        Some(lag as f32 + offset)
    }
}

/// Sum of squared differences, in eight lanes so it vectorises.
fn squared_difference(a: &[f32], b: &[f32]) -> f32 {
    let (a8, b8) = (a.chunks_exact(8), b.chunks_exact(8));
    let tail: f32 = (a8.remainder().iter().zip(b8.remainder()))
        .map(|(x, y)| (x - y) * (x - y))
        .sum();
    let mut lanes = [0f32; 8];
    for (x, y) in a8.zip(b8) {
        for i in 0..8 {
            let d = x[i] - y[i];
            lanes[i] += d * d;
        }
    }
    lanes.iter().sum::<f32>() + tail
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub const SR: u32 = 48_000;

    /// A voice-like tone: eight harmonics falling off as 1/k.
    pub fn tone(hz: f32, n: usize) -> Vec<f32> {
        let w = std::f32::consts::TAU * hz / SR as f32;
        (0..n)
            .map(|i| {
                (1..=8)
                    .map(|k| (w * k as f32 * i as f32).sin() / k as f32)
                    .sum::<f32>()
                    * 0.3
            })
            .collect()
    }

    pub fn detect(samples: &[f32]) -> Option<f32> {
        let mut d = Detector::new(SR);
        samples.iter().for_each(|&x| d.push(x));
        d.detect()
    }

    #[test]
    fn finds_the_period_from_bass_to_soprano() {
        for hz in [82.4, 110.0, 220.0, 440.0, 1_046.5] {
            let period = detect(&tone(hz, 4_800)).expect("pitched");
            let expected = SR as f32 / hz;
            assert!(
                (period / expected - 1.0).abs() < 1e-3,
                "{hz} Hz: {period} vs {expected}"
            );
        }
    }

    #[test]
    fn silence_and_noise_have_no_pitch() {
        assert_eq!(detect(&[0.0; 4_800]), None);
        let mut seed = 1u32;
        let noise: Vec<f32> = (0..4_800)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 8) as f32 / (1 << 24) as f32 - 0.5
            })
            .collect();
        assert_eq!(detect(&noise), None);
    }
}
