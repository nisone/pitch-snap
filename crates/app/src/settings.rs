//! What the window remembers between runs: key, scale, retune speed and mic, as
//! `name = value` lines in ~/.config/pitch-snap/settings. On/off and "hear yourself"
//! aren't kept: it always starts on, and silent, in case there are no headphones.

use std::path::PathBuf;

use pitch_snap_dsp::{Config, NOTE_NAMES};

/// The slowest retune speed the window offers, in ms.
pub const MAX_RETUNE_MS: f32 = 200.0;

#[derive(Debug, Default, PartialEq)]
pub struct Settings {
    pub tuner: Config,
    /// A node name.
    pub mic: Option<String>,
}

fn path() -> Option<PathBuf> {
    let config = (std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from))
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".config")))?;
    Some(config.join("pitch-snap/settings"))
}

/// The saved settings, with defaults for any missing or unreadable.
pub fn load() -> Settings {
    let text = path().and_then(|p| std::fs::read_to_string(p).ok());
    parse(&text.unwrap_or_default())
}

pub fn save(settings: &Settings) {
    let Some(path) = path() else { return };
    let dir = path.parent().expect("a file in a directory");
    let result =
        std::fs::create_dir_all(dir).and_then(|()| std::fs::write(&path, format(settings)));
    if let Err(e) = result {
        eprintln!("pitch-snap: can't save settings to {}: {e}", path.display());
    }
}

fn parse(text: &str) -> Settings {
    let mut settings = Settings::default();
    let tuner = &mut settings.tuner;
    for (name, value) in text.lines().filter_map(|line| line.split_once('=')) {
        let value = value.trim();
        match name.trim() {
            "key" => tuner.key = pitch_snap_dsp::key(value).unwrap_or(tuner.key),
            "scale" => tuner.scale = value.parse().unwrap_or(tuner.scale),
            "retune_ms" => {
                let ms = value.parse().ok();
                tuner.retune_ms =
                    (ms.filter(|ms| (0.0..=MAX_RETUNE_MS).contains(ms))).unwrap_or(tuner.retune_ms);
            }
            "mic" if !value.is_empty() => settings.mic = Some(value.to_owned()),
            _ => {}
        }
    }
    settings
}

fn format(settings: &Settings) -> String {
    let Config {
        key,
        scale,
        retune_ms,
        ..
    } = settings.tuner;
    let key = NOTE_NAMES[usize::from(key)];
    let scale = format!("{scale:?}").to_lowercase();
    let mut text = format!("key = {key}\nscale = {scale}\nretune_ms = {retune_ms}\n");
    if let Some(mic) = &settings.mic {
        text += &format!("mic = {mic}\n");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use pitch_snap_dsp::Scale;

    #[test]
    fn settings_survive_a_round_trip_and_bad_lines_are_skipped() {
        let settings = Settings {
            tuner: Config {
                key: 9,
                scale: Scale::Minor,
                retune_ms: 65.0,
                bypass: false,
            },
            mic: Some("alsa_input.usb-mic".into()),
        };
        assert_eq!(parse(&format(&settings)), settings);
        let bad = "key = H\nscale = dorian\nretune_ms = -5\nretune_ms = nan\nmic =\njunk";
        assert_eq!(parse(bad), Settings::default());
    }
}
