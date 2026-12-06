//! Pitch shifter: time-domain PSOLA. Hann-windowed grains two periods long are taken
//! from the input one period apart and overlap-added `period / ratio` apart. That moves
//! the pitch and keeps the spectral envelope, the voice's formants, so a shifted voice
//! doesn't turn into a chipmunk. Grains needn't sit on glottal pulses: any two taken one
//! period apart hold the same waveform.

use std::f32::consts::PI;

pub struct Shifter {
    max_period: usize,
    // Rings indexed by absolute time: the input, and the output's windowed sum and
    // window sum, so overlaps of any spacing come out at the input's level.
    input: Vec<f32>,
    sum: Vec<f32>,
    weight: Vec<f32>,
    written: usize,
    analysis: f64,  // where the current input grain is centred
    synthesis: f64, // where the next output grain goes
}

impl Shifter {
    pub fn new(max_period: usize) -> Self {
        // Inputs reach back 3 periods and ahead 2; outputs 2 ahead.
        let size = (5 * max_period + 2).next_power_of_two();
        let latency = 2 * max_period;
        Self {
            max_period,
            input: vec![0.0; size],
            sum: vec![0.0; size],
            weight: vec![0.0; size],
            // Pretend `latency` silent samples came first, so time never goes negative.
            written: latency,
            analysis: max_period as f64,
            synthesis: max_period as f64,
        }
    }

    /// Delay from input to output, samples.
    pub fn latency(&self) -> usize {
        2 * self.max_period
    }

    /// Takes one sample, returns the output from `latency()` samples ago.
    /// `period`: the input's period, samples (when it has none, any period works).
    /// `ratio`: output pitch over input pitch.
    pub fn process(&mut self, x: f32, period: f32, ratio: f32) -> f32 {
        let mask = self.input.len() - 1;
        let now = self.written;
        self.input[now & mask] = x;
        self.written += 1;
        let out = now - self.latency();

        // Place every grain that reaches `out`. A grain at `s` reads input up to
        // `analysis + period <= s + period`, which `latency` keeps within what's written.
        let period = f64::from(period.clamp(2.0, self.max_period as f32));
        let reach = (out + self.max_period) as f64;
        while self.synthesis <= reach {
            if ratio == 1.0 {
                // Unshifted (silence, consonants, a voice already in tune): copy each
                // grain from where it goes, so the output is the input, delayed.
                self.analysis = self.synthesis;
            } else {
                // The last input grain at or before the output one: repeated when
                // raising the pitch, skipped when lowering it.
                while self.analysis + period <= self.synthesis {
                    self.analysis += period;
                }
            }
            let (a, s) = (
                self.analysis.round() as usize,
                self.synthesis.round() as usize,
            );
            self.add_grain(a, s, period.round() as usize);
            self.synthesis += period / f64::from(ratio);
        }

        let i = out & mask;
        // |sum| <= weight * max|x|, so this never amplifies; tiny weights are silence.
        let y = self.sum[i] / self.weight[i].max(1e-3);
        (self.sum[i], self.weight[i]) = (0.0, 0.0);
        y
    }

    fn add_grain(&mut self, from: usize, to: usize, half: usize) {
        let mask = self.input.len() - 1;
        let step = PI / half as f32;
        for k in 1..2 * half {
            let w = 0.5 - 0.5 * (step * k as f32).cos();
            let (src, dst) = ((from + k - half) & mask, (to + k - half) & mask);
            self.sum[dst] += w * self.input[src];
            self.weight[dst] += w;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::yin::Detector;
    use crate::yin::tests::{SR, detect, tone};

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt()
    }

    #[test]
    fn unity_ratio_is_a_pure_delay() {
        let max = Detector::new(SR).max_period();
        let mut s = Shifter::new(max);
        let input = [tone(220.0, 4_800), tone(310.0, 4_800)].concat();
        // The period jumps halfway, and the delay stays exact through it.
        let output: Vec<f32> = (input.iter().enumerate())
            .map(|(i, &x)| s.process(x, if i < 4_800 { 218.2 } else { 154.8 }, 1.0))
            .collect();
        let delay = s.latency();
        for (n, (&y, &x)) in output[delay..].iter().zip(&input).enumerate().skip(max) {
            assert!((y - x).abs() < 1e-5, "sample {n}: {y} vs {x}");
        }
    }

    #[test]
    fn moves_the_pitch_by_the_ratio_at_the_same_level() {
        let max = Detector::new(SR).max_period();
        for semitones in [-2.0, -0.5, 0.5, 2.0] {
            let mut s = Shifter::new(max);
            let ratio = 2f32.powf(semitones / 12.0);
            let input = tone(220.0, 24_000);
            let output: Vec<f32> = input
                .iter()
                .map(|&x| s.process(x, SR as f32 / 220.0, ratio))
                .collect();
            let tail = &output[12_000..];
            let hz = SR as f32 / detect(tail).expect("pitched");
            // Grains sit on whole samples, so each lands up to half a sample early or
            // late: exact on average, but a 12 ms window sees a few cents of wobble.
            let cents = 1200.0 * (hz / (220.0 * ratio)).log2();
            assert!(cents.abs() < 5.0, "{semitones}: {cents} cents");
            let level = 20.0 * (rms(tail) / rms(&input)).log10();
            assert!(level.abs() < 1.0, "{semitones}: {level} dB");
        }
    }
}
