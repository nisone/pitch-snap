//! The PipeWire side. Captures a mic, tunes it, and plays the result as "Pitch Snap", a
//! virtual mic any app can record from, and optionally to the default output, so you
//! hear yourself.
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

use pipewire as pw;
use pitch_snap_dsp::{Config, Tuner};
use pw::loop_::Signal;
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
    pub description: String,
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
                        description: (props.get("node.description"))
                            .or(props.get("node.nick"))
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
        let d = m.description.to_lowercase();
        d.contains("digital microphone") || d.contains("internal mic")
    })
}

/// A stream to trigger from another stream's process callback.
struct Peer(NonNull<pw::sys::pw_stream>);

impl Peer {
    fn new(stream: &Stream) -> Self {
        Self(NonNull::new(stream.as_raw_ptr()).expect("stream pointer"))
    }

    fn get(&self) -> &Stream {
        // SAFETY: `Stream` is a transparent wrapper over `pw_stream`, and every stream
        // is created before, and disconnected before the drop of, the listeners that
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
/// data thread locks `block`, so the lock is never contended.
fn tune(capture: &Stream, tuner: &mut Tuner, block: &Mutex<Vec<f32>>) {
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

/// Tunes `mic` (a node name; `None` for the default mic) until SIGINT or SIGTERM. With
/// `monitor`, also plays the result to the default output.
pub fn run(mic: Option<&str>, cfg: Config, monitor: bool) -> Result<(), Box<dyn Error>> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    // Before any other thread exists: signal sources block their signal in the calling
    // thread only, and PipeWire's data thread inherits that.
    let _quit = [Signal::INT, Signal::TERM].map(|signal| {
        let mainloop2 = mainloop.clone();
        mainloop
            .loop_()
            .add_signal_local(signal, move || mainloop2.quit())
    });
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context.connect_rc(None)?;

    let lost = Rc::new(RefCell::new(false));
    let _core_listener = core
        .add_listener_local()
        .error({
            let (mainloop, lost) = (mainloop.clone(), lost.clone());
            move |id, _seq, res, message| {
                eprintln!("pitch-snap: pipewire error on object {id}: {message} ({res})");
                if id == pw::core::PW_ID_CORE && res == -EPIPE {
                    *lost.borrow_mut() = true;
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
    let monitor = monitor
        .then(|| {
            StreamBox::new(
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
            )
        })
        .transpose()?;

    let block = Arc::new(Mutex::new(Vec::with_capacity(MAX_BLOCK)));
    let peers: Vec<Peer> = std::iter::once(&source)
        .chain(&monitor)
        .map(|s| Peer::new(s))
        .collect();
    let _capture_listener = capture
        .add_local_listener_with_user_data((Tuner::new(cfg, RATE), block.clone(), peers))
        .state_changed({
            let report = report("mic");
            move |_, _, _, new| report(new)
        })
        .process(|capture, (tuner, block, peers)| {
            tune(capture, tuner, block);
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
    let _monitor_listener = (monitor.as_ref())
        .map(|m| playback_listener(m, "monitor"))
        .transpose()?;

    let format = format_param();
    let params = || [Pod::from_bytes(&format).expect("format pod")];
    let flags = StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS;
    // Playback first, so it is active before the capture triggers it.
    for playback in std::iter::once(&source).chain(&monitor) {
        playback.connect(
            Direction::Output,
            None,
            flags | StreamFlags::TRIGGER,
            &mut params(),
        )?;
    }
    capture.connect(Direction::Input, None, flags, &mut params())?;

    mainloop.run();
    // Stop processing before the listeners, and the peers they hold, are dropped.
    for stream in [&capture, &source].into_iter().chain(&monitor) {
        stream.disconnect()?;
    }
    if *lost.borrow() {
        return Err("lost the connection to PipeWire".into());
    }
    Ok(())
}
