//! The PipeWire side, on a thread of its own. Captures a mic, tunes it, and plays the
//! result as "Pitch Snap", a virtual mic any app can record from, and optionally to the
//! default output, so you hear yourself.
//!
//! The capture stream's process callback tunes each block and triggers the playback
//! streams, which copy it, so all of them run in the same graph cycle (the scheme of
//! PipeWire's module-loopback). They share a `node.group`, so one driver runs them, and
//! a `node.link-group`, so WirePlumber never links Pitch Snap's capture to its own mic.

use std::cell::RefCell;
use std::error::Error;
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use pipewire as pw;
use pitch_snap_dsp::{Config, Reading, Tuner};
use pw::properties::properties;
use pw::spa::buffer::Data;
use pw::spa::param::audio::{AudioFormat, AudioInfoRaw, MAX_CHANNELS};
use pw::spa::pod::{Object, Pod, Value, serialize::PodSerializer};
use pw::spa::utils::Direction;
use pw::stream::{Stream, StreamBox, StreamFlags, StreamState};

// ponytail: fixed rate; PipeWire resamples the mic to it. Follow the negotiated rate
// (rebuild the Tuner in param_changed) if that resampling ever matters.
const RATE: u32 = 48_000;
const GROUP: &str = "pitch-snap";
/// The virtual mic's node name.
const NODE_NAME: &str = "pitch_snap";
/// A graph cycle of 256 frames (5.3 ms): what you hear is the tuner's 25 ms late, plus
/// about two cycles and the output device's buffer.
const LATENCY: &str = "256/48000";
/// The most one cycle carries: PipeWire's largest quantum.
const MAX_BLOCK: usize = 8_192;
const EPIPE: i32 = 32;

/// An audio source, as PipeWire names it.
pub struct Mic {
    pub name: String,
    /// Its short name ("Digital Microphone") or, without one, its description.
    pub label: String,
}

/// The mics there are, Pitch Snap's own excepted.
pub fn mics() -> Result<Vec<Mic>, Box<dyn Error>> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context.connect_rc(None)?;
    let registry = core.get_registry()?;
    let found = Rc::new(RefCell::new(Vec::new()));
    // The server answers the sync after it has announced every object.
    let pending = core.sync(0)?;
    let _core_listener = core
        .add_listener_local()
        .done({
            let mainloop = mainloop.clone();
            move |id, seq| {
                if id == pw::core::PW_ID_CORE && seq == pending {
                    mainloop.quit();
                }
            }
        })
        .register();
    let _registry_listener = registry
        .add_listener_local()
        .global({
            let found = found.clone();
            move |global| {
                let Some(props) = global.props else { return };
                let Some(name) = props.get("node.name") else {
                    return;
                };
                if props.get("media.class") == Some("Audio/Source") && name != NODE_NAME {
                    found.borrow_mut().push(Mic {
                        name: name.to_owned(),
                        label: (props.get("node.nick"))
                            .or(props.get("node.description"))
                            .unwrap_or(name)
                            .to_owned(),
                    });
                }
            }
        })
        .register();
    mainloop.run();
    Ok(found.take())
}

/// The laptop's built-in mic, by the names PipeWire usually gives it.
pub fn built_in(mics: &[Mic]) -> Option<&Mic> {
    mics.iter().find(|m| {
        let label = m.label.to_lowercase();
        label.contains("digital microphone") || label.contains("internal mic")
    })
}

/// What the window and the audio thread share.
#[derive(Default)]
pub struct Shared {
    /// The tuner's settings. The audio thread picks up changes within a cycle.
    pub config: Mutex<Config>,
    /// The tuner's latest reading.
    pub reading: Mutex<Reading>,
}

enum Command {
    Monitor(bool),
    Quit,
}

/// The audio, running until dropped.
pub struct Engine {
    commands: pw::channel::Sender<Command>,
    thread: Option<JoinHandle<Result<(), String>>>,
}

impl Engine {
    /// Starts tuning `mic` (a node name; `None` for the default mic).
    pub fn start(mic: Option<String>, monitor: bool, shared: Arc<Shared>) -> Self {
        let (commands, receiver) = pw::channel::channel();
        let thread = std::thread::spawn(move || {
            run(mic.as_deref(), monitor, shared, receiver).map_err(|e| e.to_string())
        });
        Self {
            commands,
            thread: Some(thread),
        }
    }

    /// Plays the tuned voice to the default output, or stops.
    pub fn set_monitor(&self, on: bool) {
        let _ = self.commands.send(Command::Monitor(on));
    }

    /// Why the audio stopped, once, if it has.
    pub fn error(&mut self) -> Option<String> {
        if !self.thread.as_ref()?.is_finished() {
            return None;
        }
        match self.thread.take()?.join() {
            Ok(Ok(())) => Some("the audio stopped".into()),
            Ok(Err(e)) => Some(e),
            Err(_) => Some("the audio thread crashed".into()),
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// A stream to trigger from another stream's process callback.
struct Peer(NonNull<pw::sys::pw_stream>);

impl Peer {
    fn new(stream: &Stream) -> Self {
        Self(NonNull::new(stream.as_raw_ptr()).expect("stream pointer"))
    }

    fn get(&self) -> &Stream {
        // SAFETY: `Stream` is a transparent wrapper over `pw_stream`, and every stream
        // is created before, and outlives, the listeners and the command handler that
        // hold a `Peer`.
        unsafe { &*self.0.as_ptr().cast::<Stream>() }
    }
}

fn format_param() -> Vec<u8> {
    let mut info = AudioInfoRaw::new();
    info.set_format(AudioFormat::F32LE);
    info.set_rate(RATE);
    info.set_channels(1);
    let mut position = [0; MAX_CHANNELS];
    position[0] = pw::spa::sys::SPA_AUDIO_CHANNEL_MONO;
    info.set_position(position);
    let format = Value::Object(Object {
        type_: pw::spa::sys::SPA_TYPE_OBJECT_Format,
        id: pw::spa::sys::SPA_PARAM_EnumFormat,
        properties: info.into(),
    });
    PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &format)
        .expect("format pod")
        .0
        .into_inner()
}

/// A buffer's samples: the chunk's valid region of an input, all of an output.
fn samples(d: &mut Data, valid_only: bool) -> &mut [f32] {
    let (offset, size) = (d.chunk().offset() as usize, d.chunk().size() as usize);
    let Some(bytes) = d.data() else {
        return &mut [];
    };
    let bytes = if valid_only {
        let offset = offset.min(bytes.len());
        let end = offset + size.min(bytes.len() - offset);
        &mut bytes[offset..end]
    } else {
        bytes
    };
    // SAFETY: every bit pattern is a valid f32. PipeWire aligns its buffers; a
    // misaligned one would read as empty rather than garbage.
    match unsafe { bytes.align_to_mut::<f32>() } {
        ([], s, _) => s,
        _ => &mut [],
    }
}

/// Tunes the mic's new samples into `block`, for the playback streams to copy. Only the
/// data thread locks `block`, so the lock is never contended; the window holds the
/// shared locks for a moment at most, and a cycle that finds one taken skips it.
fn tune(capture: &Stream, tuner: &mut Tuner, block: &Mutex<Vec<f32>>, shared: &Shared) {
    if let Ok(cfg) = shared.config.try_lock() {
        tuner.set_config(*cfg);
    }
    let Ok(mut block) = block.try_lock() else {
        return;
    };
    block.clear();
    while let Some(mut buffer) = capture.dequeue_buffer() {
        let [data] = buffer.datas_mut() else {
            continue;
        };
        let samples = samples(data, true);
        let start = block.len();
        let n = samples.len().min(block.capacity() - start);
        block.extend_from_slice(&samples[..n]);
        tuner.process(&mut block[start..]);
    }
    if let Ok(mut reading) = shared.reading.try_lock() {
        *reading = tuner.reading();
    }
}

/// Copies `block` into a playback stream's next buffer.
fn play(stream: &Stream, block: &Mutex<Vec<f32>>) {
    let Ok(block) = block.try_lock() else {
        return;
    };
    let Some(mut buffer) = stream.dequeue_buffer() else {
        return;
    };
    let [data] = buffer.datas_mut() else {
        return;
    };
    let out = samples(data, false);
    let n = block.len().min(out.len());
    out[..n].copy_from_slice(&block[..n]);
    let chunk = data.chunk_mut();
    *chunk.offset_mut() = 0;
    *chunk.stride_mut() = 4;
    *chunk.size_mut() = (n * 4) as u32;
}

fn report(what: &'static str) -> impl Fn(StreamState) {
    move |state| {
        if let StreamState::Error(e) = state {
            eprintln!("pitch-snap: {what}: {e}");
        }
    }
}

fn run(
    mic: Option<&str>,
    monitor: bool,
    shared: Arc<Shared>,
    commands: pw::channel::Receiver<Command>,
) -> Result<(), Box<dyn Error>> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context.connect_rc(None)?;

    // Why the audio has to stop.
    let failure: Rc<RefCell<Option<String>>> = Rc::default();
    let _core_listener = core
        .add_listener_local()
        .error({
            let (mainloop, failure) = (mainloop.clone(), failure.clone());
            move |id, _seq, res, message| {
                eprintln!("pitch-snap: pipewire error on object {id}: {message} ({res})");
                if id == pw::core::PW_ID_CORE && res == -EPIPE {
                    *failure.borrow_mut() = Some("lost the connection to PipeWire".into());
                    mainloop.quit();
                }
            }
        })
        .register();

    let mut capture_props = properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::NODE_NAME => "pitch_snap.capture",
        *pw::keys::NODE_DESCRIPTION => "Pitch Snap",
        *pw::keys::NODE_GROUP => GROUP,
        *pw::keys::NODE_LINK_GROUP => GROUP,
        *pw::keys::NODE_LATENCY => LATENCY,
    };
    if let Some(mic) = mic {
        capture_props.insert("target.object", mic);
        // If the mic goes away, wait for it rather than fall back to another.
        capture_props.insert("node.dont-fallback", "true");
    }
    let capture = StreamBox::new(&core, "pitch-snap-capture", capture_props)?;
    let source = StreamBox::new(
        &core,
        "pitch-snap",
        properties! {
            *pw::keys::MEDIA_CLASS => "Audio/Source",
            *pw::keys::NODE_NAME => NODE_NAME,
            *pw::keys::NODE_DESCRIPTION => "Pitch Snap",
            *pw::keys::NODE_GROUP => GROUP,
            *pw::keys::NODE_LINK_GROUP => GROUP,
            *pw::keys::NODE_VIRTUAL => "true",
            *pw::keys::NODE_LATENCY => LATENCY,
        },
    )?;
    // Always there, inactive while not wanted, so switching it needs no new stream.
    let monitor_stream = StreamBox::new(
        &core,
        "pitch-snap-monitor",
        properties! {
            *pw::keys::MEDIA_TYPE => "Audio",
            *pw::keys::MEDIA_CATEGORY => "Playback",
            *pw::keys::NODE_NAME => "pitch_snap.monitor",
            *pw::keys::NODE_DESCRIPTION => "Pitch Snap (hear yourself)",
            *pw::keys::NODE_GROUP => GROUP,
            *pw::keys::NODE_LINK_GROUP => GROUP,
            *pw::keys::NODE_LATENCY => LATENCY,
        },
    )?;

    let block = Arc::new(Mutex::new(Vec::with_capacity(MAX_BLOCK)));
    let tuner = Tuner::new(*shared.config.lock().expect("config"), RATE);
    let peers = [Peer::new(&source), Peer::new(&monitor_stream)];
    let _capture_listener = capture
        .add_local_listener_with_user_data((tuner, block.clone(), peers, shared))
        .state_changed({
            let (mainloop, failure) = (mainloop.clone(), failure.clone());
            move |_, _, _, new| {
                // Without the mic there's nothing to tune: say why and stop.
                if let StreamState::Error(e) = new {
                    *failure.borrow_mut() = Some(format!("can't use that mic: {e}"));
                    mainloop.quit();
                }
            }
        })
        .process(|capture, (tuner, block, peers, shared)| {
            tune(capture, tuner, block, shared);
            for peer in peers.iter() {
                let _ = peer.get().trigger_process();
            }
        })
        .register()?;
    let playback_listener = |stream: &StreamBox, what| {
        stream
            .add_local_listener_with_user_data(block.clone())
            .state_changed({
                let report = report(what);
                move |_, _, _, new| report(new)
            })
            .process(|stream, block| play(stream, block))
            .register()
    };
    let _source_listener = playback_listener(&source, "virtual mic")?;
    let _monitor_listener = playback_listener(&monitor_stream, "monitor")?;

    let format = format_param();
    let params = || [Pod::from_bytes(&format).expect("format pod")];
    let flags = StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS;
    // Playback first, so it is active before the capture triggers it.
    let trigger = flags | StreamFlags::TRIGGER;
    source.connect(Direction::Output, None, trigger, &mut params())?;
    let inactive = if monitor {
        StreamFlags::empty()
    } else {
        StreamFlags::INACTIVE
    };
    monitor_stream.connect(Direction::Output, None, trigger | inactive, &mut params())?;
    capture.connect(Direction::Input, None, flags, &mut params())?;

    let _commands = commands.attach(mainloop.loop_(), {
        let (mainloop, monitor) = (mainloop.clone(), Peer::new(&monitor_stream));
        move |command| match command {
            Command::Monitor(on) => {
                if let Err(e) = monitor.get().set_active(on) {
                    eprintln!("pitch-snap: monitor: {e}");
                }
            }
            Command::Quit => mainloop.quit(),
        }
    });

    mainloop.run();
    // Stop processing before the listeners, and the peers they hold, are dropped.
    for stream in [&capture, &source, &monitor_stream] {
        stream.disconnect()?;
    }
    match failure.take() {
        Some(failure) => Err(failure.into()),
        None => Ok(()),
    }
}
