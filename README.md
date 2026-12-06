# Pitch Snap

Real-time pitch correction for a laptop mic on Linux. It snaps your voice to the nearest
note of a key and scale. A retune speed goes from the hard, robotic effect to a natural
touch-up that keeps slides and vibrato.

```
mic ─▶ pitch detector (YIN) ─▶ nearest note of the scale ─▶ retune glide
   └─────────────────────────▶ pitch shifter (PSOLA) ─▶ Pitch Snap virtual mic
```

- The shifter moves grains of the voice closer together or further apart. That changes
  the pitch and keeps the voice's formants, so a shifted voice doesn't turn into a
  chipmunk.
- It detects 80–1100 Hz, from a bass's low E to past a soprano's high C, and adds 25 ms
  of latency (two periods of the lowest pitch).
- Once on a note, it holds that note until the voice is clearly nearer another (by 0.15
  semitones), so a voice between two notes doesn't warble.

## Status

- [x] Milestone 1: the DSP library (`crates/dsp`) and a tool that tunes a recording.
- [x] Milestone 2: PipeWire (`crates/app`): a "Pitch Snap" virtual mic any app can pick
  (Discord, OBS, Audacity, a browser), and a "hear yourself" monitor.
- [x] Milestone 3: the window: on/off, key, scale, retune speed, mic picker, and the note
  you're singing.

## Use

Needs PipeWire with WirePlumber. To build: Rust (edition 2024), PipeWire development
headers and clang (`sudo dnf install pipewire-devel clang` on Fedora).

```sh
cargo install --path crates/app
cp crates/app/pitch-snap.desktop ~/.local/share/applications/   # for the app menu
pitch-snap                # or: pitch-snap --mic usb (any part of a mic's name)
```

While the window is open, pick **Pitch Snap** as the microphone in the app you want
tuned. Closing the window removes that mic. In the window:

- **On** switches the correction; off, Pitch Snap passes your voice through untouched.
- The big note is the one you're nearest. Under it, how far off it you are ("you") and
  what comes out ("tuned"), in cents, also drawn on a strip from 50 flat to 50 sharp.
- **Mic**: it starts on the mic you used last, else the laptop's built-in mic
  (PipeWire's "Digital Microphone" or "Internal Mic"), else the default mic. Changing
  it restarts the audio, so an app recording from Pitch Snap may need to pick it again.
  It never changes your default mic.
- **Key** and **Scale** (chromatic, major, minor): the notes it snaps to.
- **Retune speed**: 0 ms is the robotic effect; 50–100 ms corrects and keeps slides and
  vibrato.
- **Hear yourself** plays the tuned voice to your default output.

It remembers the mic, key, scale and retune speed in `~/.config/pitch-snap/settings`.
It always starts on, with hearing yourself off.

Hearing yourself needs wired headphones. Bluetooth adds about 200 ms, too late to sing
along to, and laptop speakers feed back into the mic. What you hear is the tuner's 25 ms
late, plus PipeWire's buffers.

## Try it on a recording

```sh
ffmpeg -v error -i voice.wav -f f32le -ac 1 -ar 48000 - \
  | cargo run --release --example tune -- A minor 0 \
  | ffplay -v error -f f32le -ar 48000 -ch_layout mono -nodisp -autoexit -
```

The arguments are the key (`C`, `C#` … `B`), the scale (`chromatic`, `major` or `minor`)
and the retune speed in ms (0 is the robotic effect, 50–100 sounds natural). To save the
result instead of playing it, replace the `ffplay` line with
`ffmpeg -v error -f f32le -ar 48000 -ac 1 -i - tuned.wav`.

On a synthetic sung melody (held notes 20–45 cents off-key, with vibrato and slides),
retune speed 0 put 81% of the voice within 5 cents of a note, against 7% before. The tool
runs about 77 times faster than real time on one core.

## Development

```sh
cargo test
```

Needs Rust (edition 2024). The DSP crate has no dependencies.

## License

GPL-2.0-or-later. See [LICENSE](LICENSE).
