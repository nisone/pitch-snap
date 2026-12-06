//! Tunes a mono voice recording, so it can be heard before PipeWire:
//!
//!   ffmpeg -v error -i voice.wav -f f32le -ac 1 -ar 48000 - \
//!     | cargo run --release --example tune -- A minor 0 \
//!     | ffplay -v error -f f32le -ar 48000 -ch_layout mono -nodisp -autoexit -
//!
//! Arguments: key (C, C#, … B; default C), scale (chromatic, major or minor; default
//! chromatic), retune speed in ms (default 0, the robotic effect). The output lines up
//! with the input, sample for sample. Prints how much of it was pitched, and the mean
//! correction, to stderr.

use std::error::Error;
use std::io::{Read, Write};

use pitch_snap_dsp::{Config, NOTE_NAMES, Scale, Tuner};

const SAMPLE_RATE: u32 = 48_000;

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = |i: usize| args.get(i).map(String::as_str);
    let key = match arg(0) {
        None => 0,
        Some(k) => NOTE_NAMES
            .iter()
            .position(|n| n.eq_ignore_ascii_case(k))
            .ok_or(format!("unknown key {k}: one of {}", NOTE_NAMES.join(" ")))?
            as u8,
    };
    let scale = match arg(1) {
        None | Some("chromatic") => Scale::Chromatic,
        Some("major") => Scale::Major,
        Some("minor") => Scale::Minor,
        Some(s) => return Err(format!("unknown scale {s}: chromatic, major or minor").into()),
    };
    let retune_ms = arg(2).map_or(Ok(0.0), str::parse::<f32>)?;

    let mut bytes = Vec::new();
    std::io::stdin().read_to_end(&mut bytes)?;
    let mut samples: Vec<f32> = bytes
        .chunks_exact(4)
        .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
        .collect();
    let mut tuner = Tuner::new(
        Config {
            key,
            scale,
            retune_ms,
        },
        SAMPLE_RATE,
    );
    // Run the latency out at the end, then drop it from the start.
    let latency = tuner.latency();
    samples.extend(std::iter::repeat_n(0.0, latency));
    let (mut steps, mut pitched, mut correction) = (0, 0, 0.0);
    for block in samples.chunks_mut(SAMPLE_RATE as usize / 200) {
        tuner.process(block);
        let reading = tuner.reading();
        steps += 1;
        if reading.pitch.is_some() {
            pitched += 1;
            correction += reading.correction.abs();
        }
    }
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    for x in &samples[latency..] {
        out.write_all(&x.to_le_bytes())?;
    }
    out.flush()?;
    eprintln!(
        "pitched {:.0}% of the time, mean correction {:.0} cents",
        100.0 * pitched as f32 / steps as f32,
        100.0 * correction / pitched.max(1) as f32
    );
    Ok(())
}
