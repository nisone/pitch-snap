//! Pitch Snap from the command line, until the window comes:
//!
//!   pitch-snap [KEY [SCALE [RETUNE_MS]]] [--mic NAME] [--monitor]
//!   pitch-snap --mics
//!
//! Tunes the laptop's built-in mic, or the one named (any part of its name or
//! description), into a virtual mic called "Pitch Snap", until Ctrl-C. KEY is C, C# … B;
//! SCALE chromatic, major or minor; RETUNE_MS 0 (robotic) and up. --monitor also plays
//! the result to the default output, to hear yourself: use wired headphones.

mod audio;

use std::error::Error;
use std::process::ExitCode;

use pitch_snap_dsp::{Config, NOTE_NAMES, Scale};

fn main() -> ExitCode {
    run().map_or_else(
        |e| {
            eprintln!("pitch-snap: {e}");
            ExitCode::FAILURE
        },
        |()| ExitCode::SUCCESS,
    )
}

fn run() -> Result<(), Box<dyn Error>> {
    let (mut positional, mut wanted, mut monitor, mut list) = (Vec::new(), None, false, false);
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--mic" => wanted = Some(args.next().ok_or("--mic needs a name")?.to_lowercase()),
            "--monitor" => monitor = true,
            "--mics" => list = true,
            _ => positional.push(arg),
        }
    }
    let mics = audio::mics()?;
    if list {
        for mic in &mics {
            println!("{}\t{}", mic.name, mic.description);
        }
        return Ok(());
    }
    let mic = match &wanted {
        None => audio::built_in(&mics),
        Some(wanted) => Some(
            mics.iter()
                .find(|m| {
                    m.name.to_lowercase().contains(wanted)
                        || m.description.to_lowercase().contains(wanted)
                })
                .ok_or(format!(
                    "no mic matches {wanted}; pitch-snap --mics lists them"
                ))?,
        ),
    };
    let arg = |i: usize| positional.get(i).map(String::as_str);
    let cfg = Config {
        key: arg(0).map_or(Ok(0), pitch_snap_dsp::key)?,
        scale: arg(1).map_or(Ok(Scale::Chromatic), str::parse)?,
        retune_ms: arg(2).map_or(Ok(0.0), str::parse)?,
    };
    eprintln!(
        "Tuning {} to {} {:?}, retune {} ms, into the \"Pitch Snap\" mic{}. Ctrl-C stops.",
        mic.map_or("the default mic", |m| &m.description),
        NOTE_NAMES[usize::from(cfg.key)],
        cfg.scale,
        cfg.retune_ms,
        if monitor {
            ", and to the default output"
        } else {
            ""
        },
    );
    audio::run(mic.map(|m| m.name.as_str()), cfg, monitor)
}
