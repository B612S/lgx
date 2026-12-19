//! System audio capture and fan-out to the single audio client.
//!
//! The capture itself lives in the `lgx-macos-audio` helper: Core Audio
//! process taps read the macOS system mix (while a software mixer such as
//! FineTune runs, that mixer's output plus the system sound daemon, which the
//! mixer leaves untouched), mute the local playback while the taps are being
//! read, and write timestamped s16le 48 kHz stereo frames to stdout. This
//! module owns the audio QUIC listener, the lgx secure handshake,
//! the pipe between the helper and the client, and the timestamp framing that
//! lets the client align audio with the video timeline.
//!
//! Capture starts with the first authenticated audio client and stops when
//! that client goes away, so an idle server neither holds a tap nor silences
//! the Mac.

use std::io::{self, ErrorKind, Read};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use lgx_proto::secure::Secure;
use lgx_proto::{msg, secure};

/// One audio client at a time.
struct Slot {
    /// Incremented for every client that takes the slot, so a client thread
    /// that finishes late cannot clear the state of a newer client.
    generation: u64,
    tx: Option<SyncSender<Vec<u8>>>,
    /// The current client's connection. QUIC peers that vanish without a
    /// CONNECTION_CLOSE stay "connected" until the idle timeout, so a new
    /// client replaces the previous session instead of being rejected while
    /// the old slot is still draining.
    secure: Option<Arc<Secure>>,
}

struct Capture {
    child: Child,
    reader: JoinHandle<()>,
}

struct State {
    slot: Mutex<Slot>,
    capture: Mutex<Option<Capture>>,
    helper: String,
}

pub fn serve(addr: &str, token: String, helper: String) -> io::Result<()> {
    let listener = lgx_quic::Server::bind(addr)?;
    eprintln!("lgx-server-macos: audio on {addr} (QUIC)");
    let state = Arc::new(State {
        slot: Mutex::new(Slot {
            generation: 0,
            tx: None,
            secure: None,
        }),
        capture: Mutex::new(None),
        helper,
    });
    loop {
        let session = match listener.accept() {
            Ok(session) => session,
            Err(e) => {
                eprintln!("lgx-server-macos: audio accept: {e}");
                continue;
            }
        };
        let token = token.clone();
        let state = Arc::clone(&state);
        thread::Builder::new()
            .name("lgx-audio-client".into())
            .spawn(move || {
                if let Err(e) = handle(session, &token, &state) {
                    eprintln!("lgx-server-macos: audio client: {e}");
                }
            })
            .ok();
    }
}

fn handle(
    session: lgx_quic::Session,
    token: &str,
    state: &Arc<State>,
) -> io::Result<()> {
    let mut stream = session.accept_stream()?;
    let client_id = secure::server_read_id(&mut stream)?;
    let secure = Arc::new(secure::server_handshake(Box::new(stream), token)?);
    // The client re-sends the token inside the encrypted record layer; the
    // video port does not, but the audio port has always done this.
    let sent = secure.recv_bytes()?;
    let got = String::from_utf8_lossy(&sent).trim().to_string();
    if !lgx_proto::auth::eq(&got, token) {
        eprintln!("lgx-server-macos: audio: authentication failed");
        secure.close();
        return Ok(());
    }

    // New clients opt in to the LGXA timestamp framing immediately after the
    // token. Wait briefly; an old client sends nothing, and keeping raw PCM
    // for it means a client/server package mismatch cannot turn audio into
    // noise. The flag is client -> server, so an old server that never reads
    // it is unaffected.
    let _ = secure.set_read_timeout(Some(Duration::from_millis(250)));
    let mut framed = false;
    let mut flac = false;
    // The client sends its capabilities back to back; an old client sends
    // nothing and the timeout ends the loop.
    while let Ok((m, _)) = secure.recv_msg() {
        match m.typ {
            msg::AUDIO_SYNC => framed = true,
            msg::AUDIO_FLAC => flac = true,
            _ => break,
        }
    }
    let _ = secure.set_read_timeout(None);

    let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(4);
    let generation = {
        let mut slot = state.slot.lock().unwrap();
        if let Some(previous) = slot.secure.take() {
            // The old client may be a process that exited without closing its
            // QUIC connection; drop it so its slot is released immediately.
            eprintln!("lgx-server-macos: audio: replacing previous client");
            previous.close();
        }
        slot.generation += 1;
        slot.tx = Some(tx);
        slot.secure = Some(Arc::clone(&secure));
        slot.generation
    };
    eprintln!("lgx-server-macos: audio client {client_id} connected");

    if let Err(e) = start_capture(state, framed, flac) {
        eprintln!("lgx-server-macos: audio capture unavailable: {e}");
        unregister(state, generation);
        secure.close();
        return Ok(());
    }

    // The helper writes paced silence continuously, so a long quiet pipe means
    // it is wedged (for example waiting for the System Audio Recording
    // permission). Drop the client instead of leaving the slot busy forever.
    while let Ok(chunk) = rx.recv_timeout(Duration::from_secs(30)) {
        if secure.send_bytes(&chunk).is_err() {
            break;
        }
    }
    secure.close();
    unregister(state, generation);
    eprintln!("lgx-server-macos: audio client {client_id} disconnected");
    Ok(())
}

fn unregister(state: &Arc<State>, generation: u64) {
    let mut slot = state.slot.lock().unwrap();
    if slot.generation == generation {
        slot.tx = None;
        slot.secure = None;
    }
    if slot.tx.is_some() {
        return;
    }
    let capture = state.capture.lock().unwrap().take();
    drop(slot);
    if let Some(capture) = capture {
        stop_capture(capture);
    }
}

fn start_capture(state: &Arc<State>, framed: bool, flac: bool) -> Result<(), String> {
    let mut capture = state.capture.lock().unwrap();
    if capture.is_some() {
        return Ok(());
    }
    let mut child = Command::new(&state.helper)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| format!("cannot start {}: {e}", state.helper))?;
    let stdout = match child.stdout.take() {
        Some(stdout) => stdout,
        None => {
            let _ = child.kill();
            let _ = child.wait();
            return Err("audio helper has no stdout".into());
        }
    };
    let sink = Arc::clone(state);
    let reader = thread::Builder::new()
        .name("lgx-audio-read".into())
        .spawn(move || read_pcm(stdout, sink, framed, flac))
        .map_err(|e| format!("audio reader thread: {e}"))?;
    *capture = Some(Capture { child, reader });
    Ok(())
}

/// Reads framed PCM from the helper and hands it to the audio client. Each
/// helper write is `u64 LE timestamp, u32 LE byte count, s16le stereo`; the
/// record sent to the client is `LGXA`, `u64 LE ts_us`, `u32 LE byte count`,
/// then PCM, so a client that needs A/V sync can rebuild the server timeline.
/// Chunks are dropped, not queued, when the client falls behind: a growing
/// backlog would turn into latency, and the client already reports underruns.
fn read_pcm(mut stdout: impl Read, state: Arc<State>, framed: bool, flac: bool) {
    let mut framer = if flac { FlacFramer::new() } else { None };
    let mut pcm_out = Vec::new();
    let mut header = [0u8; 12];
    let mut dropped = 0u64;
    let mut last_report = Instant::now();
    loop {
        if let Err(e) = stdout.read_exact(&mut header) {
            if e.kind() == ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        let ts_ns = u64::from_le_bytes(header[0..8].try_into().unwrap());
        let bytes = u32::from_le_bytes(header[8..12].try_into().unwrap()) as usize;
        // The tap writes at most one aggregate buffer; the pacer writes at
        // most 100 ms of silence. Reject garbage rather than allocating it.
        if bytes == 0 || bytes > 128 * 1024 || !bytes.is_multiple_of(4) {
            eprintln!("lgx-server-macos: audio: bad helper frame size {bytes}");
            break;
        }
        let mut pcm = vec![0u8; bytes];
        if stdout.read_exact(&mut pcm).is_err() {
            break;
        }
        let ts_us = ts_ns / 1000;
        let record = if flac {
            // One self-contained FLAC frame per chunk keeps the timestamp on
            // the ring; PCM is the fallback when a chunk cannot be framed or
            // would not shrink.
            match framer.as_mut().and_then(|f| f.frame(&pcm)) {
                Some(frame) if frame.len() < pcm.len() => {
                    let mut record = Vec::with_capacity(16 + frame.len());
                    record.extend_from_slice(b"LGXF");
                    record.extend_from_slice(&ts_us.to_le_bytes());
                    record.extend_from_slice(&(frame.len() as u32).to_le_bytes());
                    record.extend_from_slice(&frame);
                    record
                }
                _ => {
                    pcm_out.clear();
                    pcm_out.extend_from_slice(b"LGXA");
                    pcm_out.extend_from_slice(&ts_us.to_le_bytes());
                    pcm_out.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
                    pcm_out.extend_from_slice(&pcm);
                    std::mem::take(&mut pcm_out)
                }
            }
        } else if framed {
            let mut record = Vec::with_capacity(16 + pcm.len());
            record.extend_from_slice(b"LGXA");
            record.extend_from_slice(&ts_us.to_le_bytes());
            record.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
            record.extend_from_slice(&pcm);
            record
        } else {
            // Old client: raw PCM, no A/V sync.
            pcm
        };
        let slot = state.slot.lock().unwrap();
        if let Some(tx) = &slot.tx {
            if tx.try_send(record).is_err() {
                dropped += 1;
            }
        }
        drop(slot);
        if dropped > 0 && last_report.elapsed() >= Duration::from_secs(5) {
            eprintln!("lgx-server-macos: audio: dropped {dropped} chunk(s), client behind");
            dropped = 0;
            last_report = Instant::now();
        }
    }
    // The helper is gone (crash or normal stop). Release the client so the
    // slot is not left busy, even if the server never got to stop_capture().
    let mut slot = state.slot.lock().unwrap();
    slot.tx = None;
    drop(slot);
    eprintln!("lgx-server-macos: audio capture ended");
}

/// Stops the helper with SIGTERM so it can destroy the tap before exiting
/// (a SIGKILL would leave the system muted until the HAL notices).
fn stop_capture(capture: Capture) {
    let Capture { mut child, reader } = capture;
    unsafe {
        libc::kill(child.id() as i32, libc::SIGTERM);
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        }
    }
    let _ = reader.join();
    eprintln!("lgx-server-macos: audio capture stopped");
}

/// Encodes 16-bit stereo chunks as single FLAC frames (`LGXF` records).
///
/// A FLAC frame is self-contained, so the client can decode each record on its
/// own and keep the timestamp per chunk.
struct FlacFramer {
    config: flacenc::error::Verified<flacenc::config::Encoder>,
    info: flacenc::component::StreamInfo,
    frame_no: usize,
    scratch: Vec<i32>,
}

impl FlacFramer {
    fn new() -> Option<Self> {
        use flacenc::error::Verify;
        Some(Self {
            config: flacenc::config::Encoder::default().into_verified().ok()?,
            info: flacenc::component::StreamInfo::new(48_000, 2, 16).ok()?,
            frame_no: 0,
            scratch: Vec::new(),
        })
    }

    fn frame(&mut self, pcm: &[u8]) -> Option<Vec<u8>> {
        use flacenc::component::BitRepr;
        use flacenc::source::{FrameBuf, MemSource, Source};

        if pcm.len() < 64 || !pcm.len().is_multiple_of(4) {
            return None;
        }
        let channels = 2usize;
        let frames = pcm.len() / (2 * channels);
        if !(16..=65535).contains(&frames) {
            return None;
        }
        self.scratch.clear();
        self.scratch.extend(
            pcm.as_chunks::<2>()
                .0
                .iter()
                .map(|b| i16::from_le_bytes(*b) as i32),
        );
        let mut source = MemSource::from_samples(&self.scratch, channels, 16, 48_000);
        let mut fb = FrameBuf::with_size(channels, frames).ok()?;
        source.read_samples(frames, &mut fb).ok()?;
        let frame =
            flacenc::encode_fixed_size_frame(&self.config, &fb, self.frame_no, &self.info).ok()?;
        self.frame_no = self.frame_no.wrapping_add(1);
        let mut sink = flacenc::bitsink::ByteSink::new();
        frame.write(&mut sink).ok()?;
        Some(sink.as_slice().to_vec())
    }
}
