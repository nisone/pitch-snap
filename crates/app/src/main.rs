//! Pitch Snap's window: on/off, the note you're singing, the mic, key, scale, retune
//! speed, and hearing yourself. While it's open, apps can record from the "Pitch Snap"
//! mic; closing it removes that mic.
//!
//!   pitch-snap [--mic NAME]
//!
//! NAME is any part of a mic's name or label. Without it: the mic used last time, the
//! laptop's built-in mic, or the default mic, the first that's there.

mod audio;
mod settings;

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use audio::{Engine, Mic, Shared};
use eframe::egui::{
    self, Align, ComboBox, Grid, Layout, RichText, Sense, Slider, Stroke, pos2, vec2,
};
use pitch_snap_dsp::{Config, NOTE_NAMES, Reading, Scale};
use settings::{MAX_RETUNE_MS, Settings};

/// How often the note display refreshes.
const REFRESH: Duration = Duration::from_millis(33);

/// "A3" for MIDI note 57.
fn note_name(midi: i32) -> String {
    let name = NOTE_NAMES[midi.rem_euclid(12) as usize];
    format!("{name}{}", midi.div_euclid(12) - 1)
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The note being sung, big, and where the voice sits against it before and after
/// tuning, on a strip from 50 cents flat to 50 sharp.
fn note_display(ui: &mut egui::Ui, reading: Reading) {
    let (note, cents) = match (reading.pitch, reading.note) {
        (Some(pitch), Some(note)) => {
            let sung = (pitch - note as f32) * 100.0;
            (
                note_name(note),
                Some((sung, sung + reading.correction * 100.0)),
            )
        }
        _ => ("–".to_owned(), None),
    };
    let visuals = ui.visuals().clone();
    let (you, tuned) = (visuals.weak_text_color(), visuals.selection.stroke.color);
    ui.vertical_centered(|ui| {
        ui.label(RichText::new(note).size(52.0).strong());
        let text = |what: &str, value: Option<f32>| match value {
            Some(cents) => format!("{what} {cents:+.0} ¢"),
            None => format!("{what} –"),
        };
        ui.label(RichText::new(text("you", cents.map(|c| c.0))).color(you));
        ui.label(RichText::new(text("tuned", cents.map(|c| c.1))).color(tuned));
        let (rect, _) = ui.allocate_exact_size(vec2(280.0, 18.0), Sense::hover());
        let painter = ui.painter();
        let y = rect.center().y;
        painter.hline(rect.x_range(), y, Stroke::new(1.0, you));
        painter.vline(
            rect.center().x,
            rect.y_range(),
            Stroke::new(1.5, visuals.text_color()),
        );
        if let Some((sung, heard)) = cents {
            let x = |c: f32| rect.center().x + c.clamp(-50.0, 50.0) / 50.0 * rect.width() / 2.0;
            painter.circle_filled(pos2(x(sung), y), 5.0, you);
            painter.circle_filled(pos2(x(heard), y), 6.0, tuned);
        }
    });
}

struct App {
    shared: Arc<Shared>,
    engine: Option<Engine>,
    mics: Vec<Mic>,
    /// The mic being tuned, a node name; `None` for the default mic.
    mic: Option<String>,
    monitor: bool,
    /// Why the audio stopped.
    error: Option<String>,
}

impl App {
    fn new(mic: Option<String>, mics: Vec<Mic>, tuner: Config) -> Self {
        let shared = Arc::new(Shared::default());
        *lock(&shared.config) = tuner;
        Self {
            engine: Some(Engine::start(mic.clone(), false, shared.clone())),
            shared,
            mics,
            mic,
            monitor: false,
            error: None,
        }
    }

    // ponytail: changing the mic restarts all the audio, so apps recording from the
    // "Pitch Snap" mic lose it. Move just the capture stream (the `target.object`
    // metadata) if mics ever need changing mid-call.
    fn restart(&mut self) {
        self.engine = None; // stops the old one first
        self.error = None;
        let engine = Engine::start(self.mic.clone(), self.monitor, self.shared.clone());
        self.engine = Some(engine);
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        if let Some(error) = self.engine.as_mut().and_then(Engine::error) {
            self.error = Some(error);
        }
        ctx.request_repaint_after(REFRESH);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        let mut cfg = *lock(&self.shared.config);
        let reading = *lock(&self.shared.reading);
        let before = cfg;
        let mut restart = false;
        egui::CentralPanel::default().show(ui, |ui| {
            ui.spacing_mut().slider_width = 200.0;
            ui.horizontal(|ui| {
                ui.heading("Pitch Snap");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let mut on = !cfg.bypass;
                    ui.checkbox(&mut on, "On");
                    cfg.bypass = !on;
                });
            });
            if let Some(error) = &self.error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            ui.add_space(4.0);
            note_display(ui, reading);
            ui.add_space(8.0);
            ui.separator();

            Grid::new("settings")
                .num_columns(2)
                .spacing([16.0, 8.0])
                .show(ui, |ui| {
                    ui.label("Mic");
                    ui.horizontal(|ui| {
                        let selected = (self.mics.iter())
                            .find(|m| Some(&m.name) == self.mic.as_ref())
                            .map_or("Default mic", |m| m.label.as_str())
                            .to_owned();
                        ComboBox::from_id_salt("mic")
                            .selected_text(selected)
                            .width(200.0)
                            .show_ui(ui, |ui| {
                                for mic in &self.mics {
                                    let choice = Some(mic.name.clone());
                                    let label = mic.label.as_str();
                                    restart |=
                                        ui.selectable_value(&mut self.mic, choice, label).changed();
                                }
                            });
                        if ui.button("Refresh").clicked() {
                            self.mics = audio::mics().unwrap_or_default();
                        }
                    });
                    ui.end_row();

                    ui.label("Key");
                    ComboBox::from_id_salt("key")
                        .selected_text(NOTE_NAMES[usize::from(cfg.key)])
                        .show_ui(ui, |ui| {
                            for (key, name) in (0..).zip(NOTE_NAMES) {
                                ui.selectable_value(&mut cfg.key, key, name);
                            }
                        });
                    ui.end_row();

                    ui.label("Scale");
                    ComboBox::from_id_salt("scale")
                        .selected_text(format!("{:?}", cfg.scale))
                        .show_ui(ui, |ui| {
                            for scale in Scale::ALL {
                                ui.selectable_value(&mut cfg.scale, scale, format!("{scale:?}"));
                            }
                        });
                    ui.end_row();

                    ui.label("Retune speed");
                    ui.add(
                        Slider::new(&mut cfg.retune_ms, 0.0..=MAX_RETUNE_MS)
                            .step_by(1.0)
                            .fixed_decimals(0)
                            .suffix(" ms"),
                    );
                    ui.end_row();
                    ui.label("");
                    let hint = "0 ms is the robotic effect; 50–100 sounds natural";
                    ui.label(RichText::new(hint).weak());
                    ui.end_row();
                });
            ui.separator();

            if ui.checkbox(&mut self.monitor, "Hear yourself").changed()
                && let Some(engine) = &self.engine
            {
                engine.set_monitor(self.monitor);
            }
            let hint = "Use wired headphones: Bluetooth is too late to sing along to.";
            ui.label(RichText::new(hint).weak());
            ui.add_space(4.0);
            ui.label("In the app you want tuned, pick \"Pitch Snap\" as the microphone.");
        });
        if cfg != before {
            *lock(&self.shared.config) = cfg;
        }
        if restart {
            self.restart();
        }
        // A slider drag saves at most once per whole ms.
        if cfg != before || restart {
            let mic = self.mic.clone();
            settings::save(&Settings { tuner: cfg, mic });
        }
    }
}

fn main() -> eframe::Result {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let wanted = match args.as_slice() {
        [] => None,
        [flag, name] if flag == "--mic" => Some(name.to_lowercase()),
        _ => {
            eprintln!("usage: pitch-snap [--mic NAME]");
            std::process::exit(2);
        }
    };
    // An error here means PipeWire isn't reachable; the window says so when the audio
    // fails to start.
    let mics = audio::mics().unwrap_or_default();
    let saved = settings::load();
    let mic = match &wanted {
        // ponytail: a remembered mic that's unplugged today is replaced by the built-in
        // one at the next save. Keep it apart from the mic in use if that ever annoys.
        None => (saved.mic.as_ref())
            .and_then(|name| mics.iter().find(|m| &m.name == name))
            .or_else(|| audio::built_in(&mics)),
        Some(wanted) => {
            let found = mics.iter().find(|m| {
                m.name.to_lowercase().contains(wanted) || m.label.to_lowercase().contains(wanted)
            });
            if found.is_none() {
                eprintln!("pitch-snap: no mic matches {wanted}");
                std::process::exit(2);
            }
            found
        }
    }
    .map(|m| m.name.clone());

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Pitch Snap")
            .with_app_id("pitch-snap")
            .with_inner_size([420.0, 400.0])
            .with_min_inner_size([380.0, 390.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Pitch Snap",
        options,
        Box::new(|_| Ok(Box::new(App::new(mic, mics, saved.tuner)))),
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn note_names_carry_the_octave() {
        let names = [57, 60, 59, 21].map(super::note_name);
        assert_eq!(names, ["A3", "C4", "B3", "A0"]);
    }
}
