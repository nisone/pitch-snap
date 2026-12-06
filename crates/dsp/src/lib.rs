//! Pitch Snap DSP: pitch correction for a mono voice, with no audio-server code, so it
//! can be verified on its own.
//!
//! Every 5 ms the detector (YIN) measures the voice's period. Its pitch is snapped to the
//! nearest note of the key and scale, the correction glides there at the retune speed,
//! and the shifter (PSOLA) moves the voice by that much. Latency is the shifter's, two
//! periods of the lowest pitch detected: 25 ms. Nothing on the processing path allocates.

mod psola;
mod yin;

use psola::Shifter;
use yin::Detector;

pub use yin::{MAX_HZ, MIN_HZ};

/// Note names by pitch class, C = 0.
pub const NOTE_NAMES: [&str; 12] = [
    "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
];

/// Once on a note, the voice must come this much closer to another, semitones, before
/// the target moves, so a voice between two notes doesn't flip back and forth.
const HYSTERESIS: f32 = 0.15;
/// Largest correction, semitones: beyond any gap in the scales here.
const MAX_CORRECTION: f32 = 2.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Scale {
    #[default]
    Chromatic,
    Major,
    Minor,
}

impl std::str::FromStr for Scale {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "chromatic" => Ok(Self::Chromatic),
            "major" => Ok(Self::Major),
            "minor" => Ok(Self::Minor),
            _ => Err(format!("unknown scale {s}: chromatic, major or minor")),
        }
    }
}

/// The pitch class of a note name (`C`, `C#` … `B`, any case), as `Config::key` takes it.
pub fn key(name: &str) -> Result<u8, String> {
    (NOTE_NAMES.iter())
        .position(|n| n.eq_ignore_ascii_case(name))
        .map(|i| i as u8)
        .ok_or_else(|| format!("unknown key {name}: one of {}", NOTE_NAMES.join(" ")))
}

impl Scale {
    pub const ALL: [Self; 3] = [Self::Chromatic, Self::Major, Self::Minor];

    /// The scale's notes, semitones above its key.
    fn steps(self) -> &'static [i32] {
        match self {
            Self::Chromatic => &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11],
            Self::Major => &[0, 2, 4, 5, 7, 9, 11],
            Self::Minor => &[0, 2, 3, 5, 7, 8, 10],
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Config {
    /// Pitch class of the key, an index into `NOTE_NAMES`.
    pub key: u8,
    pub scale: Scale,
    /// How long the correction takes to reach the note, ms. 0 snaps at once: the hard,
    /// robotic effect. Around 50–100 corrects while keeping slides and vibrato.
    pub retune_ms: f32,
    /// Measure but don't correct: the correction glides back to none at the retune
    /// speed, so switching never clicks, and the reading still shows the nearest note.
    pub bypass: bool,
}

/// What the tuner hears and does, for display.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Reading {
    /// The voice's pitch as a MIDI note number with a fraction (69.0 = A4 = 440 Hz),
    /// `None` while it's silent or unpitched.
    pub pitch: Option<f32>,
    /// The note it's being moved to, MIDI note number.
    pub note: Option<i32>,
    /// The correction applied, semitones.
    pub correction: f32,
}

/// The nearest note of the scale to `pitch`, staying on `current` while it's nearly as
/// near.
fn nearest(pitch: f32, key: u8, scale: Scale, current: Option<i32>) -> i32 {
    let in_scale = |n: i32| scale.steps().contains(&(n - i32::from(key)).rem_euclid(12));
    let distance = |n: i32| (n as f32 - pitch).abs();
    let around = pitch.round() as i32;
    let best = (around - 6..=around + 6)
        .filter(|&n| in_scale(n))
        .min_by(|&a, &b| distance(a).total_cmp(&distance(b)))
        .expect("every scale has a note within a tritone");
    match current {
        Some(n) if in_scale(n) && distance(n) < distance(best) + HYSTERESIS => n,
        _ => best,
    }
}

pub struct Tuner {
    cfg: Config,
    sample_rate: u32,
    hop: usize,
    since_hop: usize,
    detector: Detector,
    shifter: Shifter,
    period: f32,
    ratio: f32,
    reading: Reading,
}

impl Tuner {
    pub fn new(cfg: Config, sample_rate: u32) -> Self {
        let detector = Detector::new(sample_rate);
        Self {
            cfg,
            sample_rate,
            hop: sample_rate as usize / 200,
            since_hop: 0,
            shifter: Shifter::new(detector.max_period()),
            period: sample_rate as f32 / 200.0,
            detector,
            ratio: 1.0,
            reading: Reading::default(),
        }
    }

    /// Takes effect at the next 5 ms step, keeping the correction under way.
    pub fn set_config(&mut self, cfg: Config) {
        self.cfg = cfg;
    }

    /// Delay from input to output, samples.
    pub fn latency(&self) -> usize {
        self.shifter.latency()
    }

    pub fn reading(&self) -> Reading {
        self.reading
    }

    /// Tunes a block of mono audio in place.
    pub fn process(&mut self, samples: &mut [f32]) {
        for x in samples {
            self.detector.push(*x);
            self.since_hop += 1;
            if self.since_hop == self.hop {
                self.since_hop = 0;
                self.step();
            }
            *x = self.shifter.process(*x, self.period, self.ratio);
        }
    }

    fn step(&mut self) {
        let Some(period) = self.detector.detect() else {
            self.reading = Reading::default();
            self.ratio = 1.0;
            return;
        };
        self.period = period;
        let pitch = 69.0 + 12.0 * (self.sample_rate as f32 / period / 440.0).log2();
        let note = nearest(pitch, self.cfg.key, self.cfg.scale, self.reading.note);
        let target = if self.cfg.bypass {
            0.0
        } else {
            note as f32 - pitch
        };
        let step_ms = 1_000.0 * self.hop as f32 / self.sample_rate as f32;
        let glide = if self.cfg.retune_ms > 0.0 {
            1.0 - (-step_ms / self.cfg.retune_ms).exp()
        } else {
            1.0 // also when retune_ms is NaN
        };
        // A new phrase starts uncorrected and glides in, like a held note.
        let from = self.reading.correction;
        let correction = (from + (target - from) * glide).clamp(-MAX_CORRECTION, MAX_CORRECTION);
        self.ratio = 2f32.powf(correction / 12.0);
        self.reading = Reading {
            pitch: Some(pitch),
            note: Some(note),
            correction,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::yin::tests::{SR, detect, tone};

    const C: u8 = 0;
    const D: u8 = 2;
    const A: u8 = 9;

    #[test]
    fn snaps_to_the_nearest_note_of_the_scale() {
        assert_eq!(nearest(69.3, C, Scale::Chromatic, None), 69);
        assert_eq!(nearest(68.6, C, Scale::Chromatic, None), 69);
        // F# (66) isn't in C major: G (67) is nearer than F (65).
        assert_eq!(nearest(66.4, C, Scale::Major, None), 67);
        // It is in D major.
        assert_eq!(nearest(66.4, D, Scale::Major, None), 66);
        // A minor has C major's notes: no C#, so D (62) beats C (60).
        assert_eq!(nearest(61.2, A, Scale::Minor, None), 62);
        // Octaves and negative numbers wrap.
        assert_eq!(nearest(30.3, C, Scale::Major, None), 31);
    }

    #[test]
    fn a_voice_between_two_notes_stays_on_the_one_it_was_on() {
        assert_eq!(nearest(67.55, C, Scale::Chromatic, Some(67)), 67);
        assert_eq!(nearest(67.45, C, Scale::Chromatic, Some(68)), 68);
        assert_eq!(nearest(67.7, C, Scale::Chromatic, Some(67)), 68);
        // A note outside the scale (after a key change) is left at once.
        assert_eq!(nearest(66.1, C, Scale::Major, Some(66)), 67);
    }

    /// Tunes a steady tone; returns the tuner and the output's pitch over its last half.
    fn tune(cfg: Config, hz: f32, seconds: f32) -> (Tuner, f32) {
        let mut tuner = Tuner::new(cfg, SR);
        let mut samples = tone(hz, (seconds * SR as f32) as usize);
        tuner.process(&mut samples);
        let tail = &samples[samples.len() / 2..];
        (tuner, SR as f32 / detect(tail).expect("pitched"))
    }

    #[test]
    fn an_off_key_voice_lands_on_the_note() {
        // 225 Hz is 0.39 semitones above A3 (220 Hz, note 57).
        let (tuner, hz) = tune(Config::default(), 225.0, 1.0);
        assert!((hz / 220.0 - 1.0).abs() < 2e-3, "{hz}");
        let reading = tuner.reading();
        assert_eq!(reading.note, Some(57));
        assert!((reading.correction + 0.389).abs() < 0.01, "{reading:?}");
        // In C# major there's no A: it goes up to A# (233.1 Hz) instead.
        let cfg = Config {
            key: 1,
            scale: Scale::Major,
            ..Config::default()
        };
        let (_, hz) = tune(cfg, 225.0, 1.0);
        assert!((hz / 233.08 - 1.0).abs() < 2e-3, "{hz}");
    }

    #[test]
    fn retune_speed_sets_how_fast_the_correction_arrives() {
        let correction = |retune_ms| {
            let cfg = Config {
                retune_ms,
                ..Config::default()
            };
            tune(cfg, 225.0, 0.25).0.reading().correction / -0.389
        };
        assert!((correction(0.0) - 1.0).abs() < 0.03);
        // 0.25 s of input is about 0.22 s of pitched steps once the detector fills.
        let slow = correction(200.0);
        assert!((0.55..0.8).contains(&slow), "{slow}");
        let slower = correction(2_000.0);
        assert!((0.05..0.2).contains(&slower), "{slower}");
    }

    #[test]
    fn bypass_measures_without_correcting() {
        let cfg = Config {
            bypass: true,
            ..Config::default()
        };
        let (tuner, hz) = tune(cfg, 225.0, 1.0);
        assert!((hz / 225.0 - 1.0).abs() < 2e-3, "{hz}");
        let reading = tuner.reading();
        assert_eq!((reading.note, reading.correction), (Some(57), 0.0));
    }

    #[test]
    fn silence_passes_through_uncorrected() {
        let mut tuner = Tuner::new(Config::default(), SR);
        let mut samples = vec![0.0; 4_800];
        tuner.process(&mut samples);
        assert_eq!(tuner.reading(), Reading::default());
        assert!(samples.iter().all(|&x| x == 0.0));
    }
}
