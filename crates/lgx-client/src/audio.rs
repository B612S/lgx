//! Audio playback.
//!
//! Linux uses the native PipeWire stream API. macOS and Windows use the SDL3
//! playback stream (Core Audio / WASAPI underneath), which is opened on the
//! main thread because the SDL subsystem handles are main-thread bound; the
//! network reader runs on its own thread in every case.
//!
//! PCM received from the server is written into a ring buffer and the
//! playback callback drains it. No `pacat` child and no PulseAudio
//! compatibility layer are involved on Linux, so nothing can outlive the
//! client and the mixer sees the stream's real properties.
//!
//! Timestamp-aware servers prefix every record with `LGXA`, the server
//! timestamp of the first sample and the PCM length. The playback callback
//! keeps that timeline at its head; the video presenter uses it to hold a
//! frame until audio reaches the same instant. Raw PCM from an older server is
//! still accepted and simply plays without A/V sync.
//!
//! With `mute_unfocused = true`, focus loss still drains the network stream
//! but discards it; the playback stream keeps running with silence, and any
//! data already queued is dropped by the callback instead of being replayed
//! on focus regain.

use std::collections::VecDeque;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lgx_proto::{msg, secure, Msg};
use ringbuf::traits::{Consumer as _, Observer as _, Producer as _, Split};
use ringbuf::HeapRb;

#[cfg(target_os = "linux")]
use pipewire as pw;
#[cfg(target_os = "linux")]
use pw::properties::properties;
#[cfg(target_os = "linux")]
use pw::spa;
#[cfg(target_os = "linux")]
use pw::spa::pod::Pod;

#[cfg(not(target_os = "linux"))]
use sdl3::audio::{AudioCallback, AudioFormat, AudioSpec, AudioStream, AudioStreamWithCallback};

const RING_BYTES: usize = 64 * 1024;
/// Playout cushion: three server chunks at 48 kHz stereo s16le (~64 ms).
/// Two chunks left the stream with almost no margin for scheduler/network jitter.
const TARGET_BYTES: usize = 12 * 1024;
/// Only trim a runaway backlog (clock drift), never the normal cushion.
const HIGH_WATER: usize = 32 * 1024;
const LOW_WATER: usize = 16 * 1024;
/// Stereo s16le at 48 kHz: one second of PCM.
const BYTES_PER_SEC: u64 = 48_000 * 4;
/// Audio records from a timestamp-aware server start with this magic. Old
/// servers send raw PCM and are played without A/V sync.
const AUDIO_MAGIC: &[u8; 4] = b"LGXA";
/// `LGXF` + u64 LE timestamp + u32 LE length + one FLAC frame.
const FLAC_MAGIC: &[u8; 4] = b"LGXF";

/// Shared A/V clock. `head_us` is the server capture/write timestamp of the
/// next sample the playback callback will consume; the video presenter holds a
/// frame until the audio reaches the same point on the server timeline.
pub struct Sync {
    pub head_us: AtomicU64,
    pub active: AtomicBool,
    pub paused: AtomicBool,
}

impl Sync {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            head_us: AtomicU64::new(0),
            active: AtomicBool::new(false),
            paused: AtomicBool::new(false),
        })
    }
}

#[derive(Clone, Copy)]
struct ChunkInfo {
    /// Absolute producer byte offset of this chunk in the PCM stream.
    start: u64,
    len: u32,
    /// Server timestamp of the chunk's first sample, in microseconds.
    ts_us: u64,
}

#[derive(Default)]
struct Timeline {
    infos: VecDeque<ChunkInfo>,
    produced: u64,
    consumed: u64,
}

impl Timeline {
    fn push(&mut self, ts_us: u64, len: usize) {
        if ts_us == 0 || len == 0 {
            return;
        }
        self.infos.push_back(ChunkInfo {
            start: self.produced,
            len: len as u32,
            ts_us,
        });
        self.produced += len as u64;
        // A stalled consumer must not grow an unbounded metadata queue.
        while self.infos.len() > 1024 {
            self.infos.pop_front();
        }
    }

    fn refresh(&mut self, sync: &Sync) {
        while let Some(front) = self.infos.front() {
            if self.consumed >= front.start + front.len as u64 {
                self.infos.pop_front();
            } else {
                break;
            }
        }
        if let Some(front) = self.infos.front() {
            let delta = self.consumed.saturating_sub(front.start);
            let head = front.ts_us + delta * 1_000_000 / BYTES_PER_SEC;
            sync.head_us.store(head, Ordering::Relaxed);
            sync.active.store(true, Ordering::Relaxed);
        } else {
            sync.active.store(false, Ordering::Relaxed);
        }
    }
}

struct PlaybackState {
    cons: ringbuf::HeapCons<u8>,
    /// Set while the window is unfocused and `mute_unfocused` is active.
    paused: Arc<AtomicBool>,
    /// Callbacks that ran out of queued audio and had to emit silence.
    underruns: Arc<AtomicU64>,
    /// Wait for one quantum before starting, instead of playing half a
    /// buffer followed by silence.
    prebuffer: bool,
    timeline: Arc<Mutex<Timeline>>,
    sync: Arc<Sync>,
    /// Consumed bytes not yet accounted for while the producer holds the
    /// timeline lock.
    pending_consumed: u64,
}

impl PlaybackState {
    fn advance(&mut self, bytes: usize) {
        if bytes == 0 {
            return;
        }
        self.pending_consumed += bytes as u64;
        if let Ok(mut timeline) = self.timeline.try_lock() {
            timeline.consumed += self.pending_consumed;
            self.pending_consumed = 0;
            timeline.refresh(&self.sync);
        }
    }

    /// Fill one playback request. The size, prebuffer and trimming policy is
    /// shared between the PipeWire and SDL callbacks so both platforms behave
    /// the same way.
    fn fill_output(&mut self, slice: &mut [u8]) {
        let size = slice.len();
        let target = TARGET_BYTES.max(size).min(RING_BYTES / 2);
        if self.paused.load(Ordering::Relaxed) {
            // Drop whatever was queued before the window lost focus.
            let mut scratch = [0u8; 8192];
            let mut drained = 0usize;
            loop {
                let n = self.cons.pop_slice(&mut scratch);
                if n == 0 {
                    break;
                }
                drained += n;
            }
            self.advance(drained);
            self.prebuffer = true;
            slice.fill(0);
        } else if self.prebuffer {
            if self.cons.occupied_len() < target {
                slice.fill(0);
            } else {
                self.prebuffer = false;
                let n = self.cons.pop_slice(slice);
                if n < size {
                    slice[n..].fill(0);
                }
                self.advance(n);
            }
        } else {
            // Keep the normal cushion. Only a runaway backlog (a very long
            // stall or clock drift) is trimmed, and then only down to
            // LOW_WATER, not on every callback: trimming to a single quantum
            // discarded most of each server chunk and produced constant
            // underrun/stutter.
            if self.cons.occupied_len() > HIGH_WATER {
                let mut scratch = [0u8; 8192];
                let mut dropped = 0usize;
                while self.cons.occupied_len() > LOW_WATER {
                    let n = self.cons.pop_slice(&mut scratch);
                    if n == 0 {
                        break;
                    }
                    dropped += n;
                }
                self.advance(dropped);
            }
            let n = self.cons.pop_slice(slice);
            if n < size {
                slice[n..].fill(0);
                self.underruns.fetch_add(1, Ordering::Relaxed);
                // Rebuild the cushion instead of continuing to run on empty;
                // otherwise one late chunk becomes a run of tiny gaps and
                // clipped syllables.
                self.prebuffer = true;
            }
            self.advance(n);
        }
    }
}

#[cfg(target_os = "linux")]
fn pipewire_thread(
    state: PlaybackState,
    quit: pw::channel::Receiver<()>,
    ready: std::sync::mpsc::SyncSender<()>,
    app_name: &str,
    media_name: &str,
) -> Result<(), String> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(|e| format!("main loop: {e}"))?;
    let context =
        pw::context::ContextRc::new(&mainloop, None).map_err(|e| format!("context: {e}"))?;
    // The mixer labels the application from the PipeWire client, not only
    // from the stream node; set the client properties as well.
    let client_props = properties! {
        *pw::keys::APP_NAME => app_name,
        *pw::keys::APP_PROCESS_BINARY => "lgx-client",
        *pw::keys::APP_ICON_NAME => "lgx",
    };
    let core = context
        .connect_rc(Some(client_props))
        .map_err(|e| format!("core: {e}"))?;

    let mut props = properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Playback",
        *pw::keys::MEDIA_ROLE => "Music",
    };
    props.insert(*pw::keys::APP_NAME, app_name);
    props.insert(*pw::keys::MEDIA_NAME, media_name);
    props.insert(*pw::keys::APP_PROCESS_BINARY, "lgx-client");
    props.insert(*pw::keys::APP_ICON_NAME, "lgx");
    // Some mixers label native streams by their node, not by
    // application.name; keep both in sync with the window title.
    props.insert(*pw::keys::NODE_NAME, app_name);
    props.insert(*pw::keys::NODE_DESCRIPTION, app_name);
    // Do not let WirePlumber suspend the stream while it is silent: the
    // first audio after a pause would otherwise be delayed or clipped.
    props.insert(*pw::keys::NODE_ALWAYS_PROCESS, "true");
    props.insert(*pw::keys::NODE_PAUSE_ON_IDLE, "false");
    props.insert("node.suspend-on-idle", "false");
    // Keep the graph latency low; the actual quantum still adapts to the
    // other clients in the graph, and the ring target follows the buffer.
    props.insert(*pw::keys::NODE_LATENCY, "1024/48000");

    let stream =
        pw::stream::StreamBox::new(&core, "lgx audio", props).map_err(|e| format!("stream: {e}"))?;
    let mut ready = Some(ready);
    let _listener = stream
        .add_local_listener_with_user_data(state)
        .state_changed(move |_, _, _, new| {
            if new == pw::stream::StreamState::Streaming {
                if let Some(tx) = ready.take() {
                    let _ = tx.send(());
                }
            }
        })
        .process(|stream, state| {
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            // `requested()` is the number of frames the graph wants this
            // cycle. This is the real quantum; the mapped buffer can be much
            // larger, and `chunk.size()` is not a reliable requested length.
            let frames = buffer.requested() as usize;
            let datas = buffer.datas_mut();
            if datas.is_empty() {
                return;
            }
            let data = &mut datas[0];
            let Some(slice) = data.data() else {
                return;
            };
            let requested = if frames > 0 {
                frames.saturating_mul(4)
            } else {
                TARGET_BYTES
            };
            let size = requested.min(slice.len()) & !3;
            state.fill_output(&mut slice[..size]);
            let chunk = data.chunk_mut();
            *chunk.offset_mut() = 0;
            *chunk.stride_mut() = 4;
            *chunk.size_mut() = size as u32;
        })
        .register()
        .map_err(|e| format!("listener: {e}"))?;

    let mut audio_info = spa::param::audio::AudioInfoRaw::new();
    audio_info.set_format(spa::param::audio::AudioFormat::S16LE);
    audio_info.set_rate(48000);
    audio_info.set_channels(2);
    let mut position = [0; spa::param::audio::MAX_CHANNELS];
    position[0] = spa::sys::SPA_AUDIO_CHANNEL_FL;
    position[1] = spa::sys::SPA_AUDIO_CHANNEL_FR;
    audio_info.set_position(position);

    let object = spa::pod::Object {
        type_: spa::sys::SPA_TYPE_OBJECT_Format,
        id: spa::sys::SPA_PARAM_EnumFormat,
        properties: audio_info.into(),
    };
    let values = spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(object),
    )
    .map_err(|e| format!("format pod: {e}"))?
    .0
    .into_inner();
    let mut params = [Pod::from_bytes(&values).ok_or("invalid format pod")?];
    stream
        .connect(
            spa::utils::Direction::Output,
            None,
            pw::stream::StreamFlags::AUTOCONNECT
                | pw::stream::StreamFlags::MAP_BUFFERS
                | pw::stream::StreamFlags::RT_PROCESS,
            &mut params,
        )
        .map_err(|e| format!("connect: {e}"))?;

    let _quit = quit.attach(mainloop.loop_(), {
        let mainloop = mainloop.clone();
        move |_| mainloop.quit()
    });
    mainloop.run();
    Ok(())
}

/// Producer side of the playback ring plus the handles the network loop needs.
#[cfg(target_os = "linux")]
type Playback = (
    ringbuf::HeapProd<u8>,
    pw::channel::Sender<()>,
    std::thread::JoinHandle<()>,
    Arc<AtomicBool>,
    Arc<AtomicU64>,
    std::sync::mpsc::Receiver<()>,
    Arc<Mutex<Timeline>>,
);

#[cfg(target_os = "linux")]
fn spawn_playback(
    app_name: &str,
    media_name: &str,
    sync: Arc<Sync>,
) -> io::Result<Playback> {
    let ring = HeapRb::<u8>::new(RING_BYTES);
    let (prod, cons) = ring.split();
    let paused = Arc::new(AtomicBool::new(false));
    let underruns = Arc::new(AtomicU64::new(0));
    let timeline = Arc::new(Mutex::new(Timeline::default()));
    let state = PlaybackState {
        cons,
        paused: paused.clone(),
        underruns: underruns.clone(),
        prebuffer: true,
        timeline: timeline.clone(),
        sync,
        pending_consumed: 0,
    };
    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let (quit_tx, quit_rx) = pw::channel::channel::<()>();
    let app_name = app_name.to_string();
    let media_name = media_name.to_string();
    let handle = std::thread::Builder::new()
        .name("lgx-pw-playback".into())
        .spawn(move || {
            if let Err(e) = pipewire_thread(state, quit_rx, ready_tx, &app_name, &media_name) {
                eprintln!("lgx-client: PipeWire playback: {e}");
            }
        })?;
    Ok((prod, quit_tx, handle, paused, underruns, ready_rx, timeline))
}

/// The network side of the audio port. Platform playback only supplies the
/// ring producer and the paused/underrun handles.
#[allow(clippy::too_many_arguments)]
fn network_loop(
    addr: &str,
    client_id: &str,
    token: &str,
    mute_unfocused: Arc<AtomicBool>,
    focus: Arc<AtomicBool>,
    sync: Arc<Sync>,
    mut audio_tx: ringbuf::HeapProd<u8>,
    timeline: Arc<Mutex<Timeline>>,
    paused: Arc<AtomicBool>,
    underruns: Arc<AtomicU64>,
    ready: std::sync::mpsc::Receiver<()>,
) -> io::Result<()> {
    // Connect the audio socket only after the playback stream is streaming.
    // Otherwise the server can send hundreds of milliseconds of audio while
    // the stream is still linking, and that backlog becomes permanent
    // latency in the ring buffer.
    let _ = ready.recv_timeout(Duration::from_secs(2));

    let session = lgx_quic::Session::connect(addr)?;
    let stream = session.open_stream()?;
    let secure = secure::client_handshake_id(Box::new(stream), client_id, token)?;
    secure.send_bytes(token.as_bytes())?;
    // Opt in to the timestamped LGXA records. An old server ignores this
    // frame (it is client -> server, so it cannot corrupt playback) and
    // keeps sending raw PCM, which the parser below still accepts.
    secure.send_msg(Msg::new(msg::AUDIO_SYNC, 0, 0, 0), &[])?;
    // Ask for lossless FLAC records. A server that predates them ignores
    // this frame and keeps sending LGXA PCM, which the parser below still
    // accepts.
    secure.send_msg(Msg::new(msg::AUDIO_FLAC, 0, 0, 0), &[])?;

    let mut total = 0u64;
    let mut last = Instant::now();
    let mut logged_sync = false;
    loop {
        let chunk = match secure.recv_bytes() {
            Ok(chunk) => chunk,
            Err(e) => break Err(e),
        };
        if chunk.is_empty() {
            break Ok(());
        }
        let mute = mute_unfocused.load(Ordering::Relaxed) && !focus.load(Ordering::Relaxed);
        paused.store(mute, Ordering::Relaxed);
        sync.paused.store(mute, Ordering::Relaxed);
        if mute {
            // Keep draining the secure stream instead of backing it up.
            continue;
        }
        // A timestamp-aware server prefixes every record with LGXA, the
        // u64 LE timestamp in microseconds and the u32 LE PCM length. A
        // plain PCM record from an old server is played without sync.
        // A FLAC record carries one self-contained frame: decode it and
        // hand the PCM to the ring with the same timestamp path as LGXA.
        if chunk.len() >= 16 && &chunk[..4] == FLAC_MAGIC {
            let ts = u64::from_le_bytes(chunk[4..12].try_into().unwrap());
            let len = u32::from_le_bytes(chunk[12..16].try_into().unwrap()) as usize;
            if len > 0 && 16 + len == chunk.len() {
                if let Some(pcm) = decode_flac(&chunk[16..]) {
                    let pushed = audio_tx.push_slice(&pcm);
                    if pushed > 0 && ts != 0 {
                        if !logged_sync {
                            logged_sync = true;
                            eprintln!("lgx-client: audio A/V timestamps enabled (FLAC)");
                        }
                        if let Ok(mut timeline) = timeline.lock() {
                            timeline.push(ts, pushed);
                        }
                    }
                    total += chunk.len() as u64;
                    if last.elapsed() >= Duration::from_secs(5) {
                        let missed = underruns.swap(0, Ordering::Relaxed);
                        eprintln!(
                            "lgx-client: audio {:.1} KiB/s on the wire, {missed} underrun(s)",
                            total as f64 / 1024.0 / last.elapsed().as_secs_f64()
                        );
                        total = 0;
                        last = Instant::now();
                    }
                    continue;
                }
            }
        }
        let (ts_us, pcm) = if chunk.len() >= 16 && &chunk[..4] == AUDIO_MAGIC {
            let ts = u64::from_le_bytes(chunk[4..12].try_into().unwrap());
            let len = u32::from_le_bytes(chunk[12..16].try_into().unwrap()) as usize;
            if len > 0 && len.is_multiple_of(4) && 16 + len == chunk.len() {
                (ts, &chunk[16..])
            } else {
                (0, &chunk[..])
            }
        } else {
            (0, &chunk[..])
        };
        let pushed = audio_tx.push_slice(pcm);
        if pushed > 0 && ts_us != 0 {
            if !logged_sync {
                logged_sync = true;
                eprintln!("lgx-client: audio A/V timestamps enabled");
            }
            if let Ok(mut timeline) = timeline.lock() {
                timeline.push(ts_us, pushed);
            }
        }
        total += chunk.len() as u64;
        if last.elapsed() >= Duration::from_secs(5) {
            // Underruns are the audible kind of quality problem; surface
            // them instead of hiding the gaps as silence. The rate is what
            // arrives on the wire, so FLAC and PCM can be compared.
            let missed = underruns.swap(0, Ordering::Relaxed);
            eprintln!(
                "lgx-client: audio {:.1} KiB/s on the wire, {missed} underrun(s)",
                total as f64 / 1024.0 / last.elapsed().as_secs_f64()
            );
            total = 0;
            last = Instant::now();
        }
    }
}

#[cfg(target_os = "linux")]
fn run_linux(
    addr: &str,
    client_id: &str,
    token: &str,
    mute_unfocused: Arc<AtomicBool>,
    focus: Arc<AtomicBool>,
    sync: Arc<Sync>,
) -> std::io::Result<()> {
    let app_name = format!("lgx - {client_id}");
    let media_name = format!("lgx audio ({client_id})");
    let (audio_tx, quit, handle, paused, underruns, ready, timeline) =
        spawn_playback(&app_name, &media_name, sync.clone())?;
    let result = network_loop(
        addr,
        client_id,
        token,
        mute_unfocused,
        focus,
        sync,
        audio_tx,
        timeline,
        paused,
        underruns,
        ready,
    );
    let _ = quit.send(());
    let _ = handle.join();
    result
}

/// SDL3 playback callback for macOS and Windows. `requested` is the number of
/// i16 samples SDL wants for the stream's stereo 48 kHz format.
#[cfg(not(target_os = "linux"))]
struct SdlPlayback {
    state: PlaybackState,
}

#[cfg(not(target_os = "linux"))]
impl AudioCallback<i16> for SdlPlayback {
    fn callback(&mut self, stream: &mut AudioStream, requested: i32) {
        let samples = requested.max(0) as usize;
        // Stereo s16le: keep whole frames.
        let bytes = (samples * 2) & !3;
        let mut pcm = vec![0u8; bytes];
        if bytes > 0 {
            self.state.fill_output(&mut pcm);
        }
        let mut out = Vec::with_capacity(samples);
        for i in (0..bytes).step_by(2) {
            out.push(i16::from_le_bytes([pcm[i], pcm[i + 1]]));
        }
        out.resize(samples, 0);
        let _ = stream.put_data_i16(&out);
    }
}

/// Keeps the platform playback stream alive for as long as the client runs.
/// The SDL handles are main-thread bound, so this value stays in `main`.
pub struct Session {
    #[cfg(target_os = "linux")]
    _thread: Option<std::thread::JoinHandle<()>>,
    #[cfg(not(target_os = "linux"))]
    _stream: Option<AudioStreamWithCallback<SdlPlayback>>,
    #[cfg(not(target_os = "linux"))]
    _audio: Option<sdl3::AudioSubsystem>,
}

/// Start audio playback and the network reader. Must be called on the main
/// thread, because SDL subsystem handles cannot move between threads.
#[allow(clippy::too_many_arguments)]
pub fn start(
    sdl: &sdl3::Sdl,
    addr: &str,
    client_id: &str,
    token: &str,
    mute_unfocused: Arc<AtomicBool>,
    focus: Arc<AtomicBool>,
    sync: Arc<Sync>,
) -> std::io::Result<Session> {
    #[cfg(target_os = "linux")]
    {
        let _ = sdl;
        let addr = addr.to_string();
        let client_id = client_id.to_string();
        let token = token.to_string();
        let handle = std::thread::Builder::new()
            .name("lgx-audio".into())
            .spawn(move || {
                if let Err(e) =
                    run_linux(&addr, &client_id, &token, mute_unfocused, focus, sync)
                {
                    eprintln!("lgx-client: audio: {e}");
                }
            })?;
        Ok(Session {
            _thread: Some(handle),
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let audio = sdl
            .audio()
            .map_err(|e| std::io::Error::other(format!("SDL audio: {e}")))?;
        let ring = HeapRb::<u8>::new(RING_BYTES);
        let (prod, cons) = ring.split();
        let paused = Arc::new(AtomicBool::new(false));
        let underruns = Arc::new(AtomicU64::new(0));
        let timeline = Arc::new(Mutex::new(Timeline::default()));
        let state = PlaybackState {
            cons,
            paused: paused.clone(),
            underruns: underruns.clone(),
            prebuffer: true,
            timeline: timeline.clone(),
            sync: sync.clone(),
            pending_consumed: 0,
        };
        let spec = AudioSpec {
            freq: Some(48000),
            channels: Some(2),
            format: Some(AudioFormat::s16_sys()),
        };
        let stream = audio
            .open_playback_stream(&spec, SdlPlayback { state })
            .map_err(|e| std::io::Error::other(format!("SDL playback: {e}")))?;
        stream
            .resume()
            .map_err(|e| std::io::Error::other(format!("SDL playback resume: {e}")))?;
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<()>(1);
        let _ = ready_tx.send(());
        let addr = addr.to_string();
        let client_id = client_id.to_string();
        let token = token.to_string();
        std::thread::Builder::new()
            .name("lgx-audio".into())
            .spawn(move || {
                if let Err(e) = network_loop(
                    &addr,
                    &client_id,
                    &token,
                    mute_unfocused,
                    focus,
                    sync,
                    prod,
                    timeline,
                    paused,
                    underruns,
                    ready_rx,
                ) {
                    eprintln!("lgx-client: audio: {e}");
                }
            })?;
        Ok(Session {
            _stream: Some(stream),
            _audio: Some(audio),
        })
    }
}

/// Decode one self-contained FLAC frame into interleaved s16le PCM.
///
/// A FLAC frame carries its own sample rate, channel count and bit depth, so
/// each record can be decoded without stream context; that is what keeps the
/// timestamp per chunk and the A/V sync intact.
fn decode_flac(frame: &[u8]) -> Option<Vec<u8>> {
    let mut reader = claxon::frame::FrameReader::new(std::io::Cursor::new(frame));
    let block = reader.read_next_or_eof(Vec::new()).ok()??;
    let samples = block.duration() as usize;
    let channels = block.channels() as usize;
    if samples == 0 || channels == 0 {
        return None;
    }
    let mut out = Vec::with_capacity(samples * channels * 2);
    for i in 0..samples {
        for c in 0..channels {
            let v = block.sample(c as u32, i as u32).clamp(-32768, 32767) as i16;
            out.extend_from_slice(&v.to_le_bytes());
        }
    }
    Some(out)
}
