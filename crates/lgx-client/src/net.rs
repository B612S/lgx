//! Client networking over QUIC.
//!
//! One bidirectional QUIC stream carries the authenticated control record
//! layer (input, clipboard, cursor, clock/control); HEVC access units arrive
//! as unreliable QUIC application datagrams on the same connection. There is
//! no TCP and no raw-UDP fallback.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lgx_proto::secure::{self, Secure};
use lgx_proto::{codec, file, msg, video, Msg};

use crate::dec::Chunk;

pub struct Hello {
    pub width: u32,
    pub height: u32,
    pub codec: u16,
}

#[derive(Clone, Copy)]
pub struct ClipPolicy {
    pub enabled: bool,
    pub rich: bool,
    /// 0 means no limit.
    pub max_bytes: usize,
}

impl Default for ClipPolicy {
    fn default() -> Self {
        Self { enabled: true, rich: true, max_bytes: 1024 * 1024 }
    }
}

impl ClipPolicy {
    fn allows(&self, len: usize) -> bool {
        self.enabled && (self.max_bytes == 0 || len <= self.max_bytes)
    }
}

/// One cursor shape sent by a server that asks the client to draw the pointer.
#[derive(Clone)]
pub struct CursorShape {
    pub width: u32,
    pub height: u32,
    pub hot_x: i32,
    pub hot_y: i32,
    pub rgba: Vec<u8>,
}

impl CursorShape {
    fn parse(body: &[u8]) -> Option<Self> {
        if body.len() < 16 {
            return None;
        }
        let width = u32::from_le_bytes(body[0..4].try_into().ok()?);
        let height = u32::from_le_bytes(body[4..8].try_into().ok()?);
        let hot_x = i32::from_le_bytes(body[8..12].try_into().ok()?);
        let hot_y = i32::from_le_bytes(body[12..16].try_into().ok()?);
        if width == 0 || height == 0 || width > 256 || height > 256 {
            return None;
        }
        if hot_x < 0 || hot_y < 0 || hot_x >= width as i32 || hot_y >= height as i32 {
            return None;
        }
        let need = 16 + (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
        if body.len() != need {
            return None;
        }
        Some(Self {
            width,
            height,
            hot_x,
            hot_y,
            rgba: body[16..].to_vec(),
        })
    }
}

/// Round-trip clock synchronisation with the server. The server stamps every
/// access unit with its own monotonic clock, so a client can only turn that
/// into a latency once it knows the offset between the two clocks.
#[derive(Default)]
pub struct Clock {
    offset_us: Option<i64>,
    best_rtt_us: u64,
    sent_local_us: Option<u64>,
}

/// Process-relative microseconds, the common time base for the clock sync.
pub fn local_us() -> u64 {
    static BASE: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    BASE.get_or_init(std::time::Instant::now)
        .elapsed()
        .as_micros() as u64
}

pub struct Conn {
    secure: Arc<Secure>,
    pub last_remote: Arc<Mutex<String>>,
    pub bytes: AtomicU64,
    /// Video access units received (before any queueing).
    pub videos: AtomicU64,
    /// Set by the reader when the server closes or the stream fails.
    pub closed: std::sync::atomic::AtomicBool,
    /// Server asked for a local cursor (it does not composite the pointer).
    pub clock: std::sync::Mutex<Clock>,
    pub local_cursor: std::sync::atomic::AtomicBool,
    /// Latest cursor shape for the locally drawn pointer.
    pub cursor: Arc<Mutex<Option<CursorShape>>>,
    /// The guest hid its pointer (for example over a video); hide the local one.
    pub cursor_hidden: std::sync::atomic::AtomicBool,
    /// Latest `RESIZE` from the server: (width, height, refresh Hz).
    pub resize: Mutex<Option<(u32, u32, u32)>>,
}

impl Conn {
    pub fn send(&self, m: Msg, payload: &[u8]) -> std::io::Result<()> {
        self.secure.send_msg(m, payload)
    }

    /// Send one clock probe. Cheap enough to run twice a second; the reply
    /// carries the server's monotonic microseconds.
    pub fn ping(&self) {
        {
            let mut c = self.clock.lock().unwrap();
            if c.sent_local_us.is_some() {
                return;
            }
            c.sent_local_us = Some(local_us());
        }
        let _ = self.send(Msg::new(msg::PING, 0, 0, 0), &[]);
    }

    /// Record a PING reply and improve the clock offset. The sample with the
    /// smallest round trip wins, because it has the least queuing noise.
    pub fn clock_reply(&self, server_us: u64) {
        let now = local_us();
        let mut c = self.clock.lock().unwrap();
        let Some(sent) = c.sent_local_us.take() else {
            return;
        };
        let rtt = now.saturating_sub(sent);
        if std::env::var_os("LGX_DEBUG_CLOCK").is_some() {
            eprintln!(
                "lgx-client: clock rtt {rtt} us, offset {} us",
                server_us as i64 - sent as i64 - rtt as i64 / 2
            );
        }
        if c.offset_us.is_none() || rtt <= c.best_rtt_us {
            c.best_rtt_us = rtt;
            c.offset_us = Some(server_us as i64 - sent as i64 - rtt as i64 / 2);
        }
    }

    /// How long ago the server captured the frame, in milliseconds, if the
    /// clock offset is known.
    pub fn frame_latency_ms(&self, capture_us: u64) -> Option<f32> {
        if capture_us == 0 {
            return None;
        }
        let offset = self.clock.lock().unwrap().offset_us?;
        let local_capture = capture_us as i64 - offset;
        Some((local_us() as i64 - local_capture) as f32 / 1000.0)
    }

    /// Tell the server the decoder is open and it may start sending video as
    /// QUIC datagrams. The server forces an IDR first. There is no fallback
    /// transport: if the QUIC datagrams do not work, video does not work.
    pub fn ask_video_ready(&self) {
        let _ = self.send(Msg::new(msg::VIDEO_READY, 0, 0, 0), &[]);
    }

    /// Consumes a display-mode change announced by the server.
    pub fn take_resize(&self) -> Option<(u32, u32, u32)> {
        self.resize.lock().unwrap().take()
    }

    /// Test hook (`LGX_FAKE_RESIZE`) that exercises the display dialog without
    /// a real compositor mode change.
    pub fn inject_resize(&self, w: u32, h: u32, fps: u32) {
        *self.resize.lock().unwrap() = Some((w, h, fps));
    }

    pub fn take_bytes(&self) -> u64 {
        self.bytes.swap(0, Ordering::Relaxed)
    }

    /// Closes the QUIC connection so the reader and video threads leave
    /// their blocking calls, which lets the decoder thread exit before
    /// GL/CUDA teardown.
    pub fn close(&self) {
        self.secure.close();
    }
}

pub fn connect(
    addr: &str,
    keymap: &[u8],
    client_id: &str,
    token: &str,
    video: Arc<ChunkQueue>,
    decoder_ready: Arc<std::sync::atomic::AtomicBool>,
    clipboard: ClipPolicy,
) -> std::io::Result<(Arc<Conn>, Hello)> {
    let session = lgx_quic::Session::connect(addr)?;
    let stream = session.open_stream()?;
    let secure = Arc::new(secure::client_handshake_id(Box::new(stream), client_id, token)?);
    secure.send_msg(
        Msg::new(msg::AUTH, 0, token.len() as i32, 0),
        token.as_bytes(),
    )?;
    secure.send_msg(Msg::new(msg::KEYMAP, 1, keymap.len() as i32, 0), keymap)?;

    secure.set_read_timeout(Some(Duration::from_secs(5)))?;
    let (hello_msg, _) = secure.recv_msg()?;
    secure.set_read_timeout(None)?;
    if hello_msg.typ != msg::HELLO {
        return Err(std::io::Error::other(format!(
            "expected HELLO, got message {:#x}",
            hello_msg.typ
        )));
    }
    let hello = Hello {
        width: hello_msg.a.max(0) as u32,
        height: hello_msg.b.max(0) as u32,
        codec: hello_msg.code,
    };
    if hello.codec != codec::HEVC {
        return Err(std::io::Error::other(format!(
            "server uses codec {}, this client only speaks HEVC",
            hello.codec
        )));
    }

    // Opt in to cursor-shape updates. Older clients never send this, so the
    // server can keep sending them only a video stream with no unknown
    // CURSOR_IMAGE payloads.
    secure.send_msg(Msg::new(msg::CURSOR_SHAPE, 0, 0, 0), &[])?;
    let last_remote: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let lr = last_remote.clone();
    let conn = Arc::new(Conn {
        secure: secure.clone(),
        last_remote,
        bytes: AtomicU64::new(0),
        videos: AtomicU64::new(0),
        closed: std::sync::atomic::AtomicBool::new(false),
        clock: std::sync::Mutex::new(Clock::default()),
        local_cursor: std::sync::atomic::AtomicBool::new(false),
        cursor: Arc::new(Mutex::new(None)),
        cursor_hidden: std::sync::atomic::AtomicBool::new(false),
        resize: Mutex::new(None),
    });
    let conn_for_reader = conn.clone();
    std::thread::Builder::new()
        .name("lgx-reader".into())
        .spawn(move || reader(secure, conn_for_reader, lr, clipboard))
        .expect("reader thread");
    let video_conn = conn.clone();
    let video_ready = decoder_ready.clone();
    std::thread::Builder::new()
        .name("lgx-video".into())
        .spawn(move || video_datagrams(session, video_conn, video, video_ready))
        .expect("video thread");
    Ok((conn, hello))
}


/// Reassemble HEVC access units from QUIC video datagrams.
///
/// QUIC datagrams are unreliable and unordered. A lost fragment loses the
/// frame; there is no NACK and no TCP fallback. When a fragment is missing or
/// a frame gap appears, the receiver drops its partial state, asks for an IDR
/// over the QUIC control stream and waits for the next complete keyframe.
fn video_datagrams(
    session: lgx_quic::Session,
    conn: Arc<Conn>,
    video: Arc<ChunkQueue>,
    decoder_ready: Arc<std::sync::atomic::AtomicBool>,
) {
    struct Partial {
        count: u16,
        got: u16,
        parts: Vec<Option<Vec<u8>>>,
        ts: u64,
        bytes: usize,
        keyframe: bool,
        last_rx: Instant,
    }

    impl Partial {
        fn new(count: u16, ts: u64, keyframe: bool) -> Self {
            Self {
                count,
                got: 0,
                parts: (0..count).map(|_| None).collect(),
                ts,
                bytes: 0,
                keyframe,
                last_rx: Instant::now(),
            }
        }

        fn complete(&self) -> bool {
            self.got == self.count
        }

        fn fill(&mut self, idx: usize, data: Vec<u8>) {
            if idx < self.parts.len() && self.parts[idx].is_none() {
                self.bytes += data.len();
                self.parts[idx] = Some(data);
                self.got += 1;
                self.last_rx = Instant::now();
            }
        }

        fn into_au(self) -> Vec<u8> {
            let mut au = Vec::with_capacity(self.bytes);
            for part in self.parts.into_iter().flatten() {
                au.extend_from_slice(&part);
            }
            au
        }
    }

    fn request_idr(conn: &Conn, last: &mut Option<Instant>) {
        if last.is_none_or(|t| t.elapsed() >= Duration::from_millis(50)) {
            *last = Some(Instant::now());
            let _ = conn.send(Msg::new(msg::IDR, 0, 0, 0), &[]);
        }
    }

    let mut dump = std::env::var_os("LGX_DUMP_BITSTREAM").map(|path| {
        let _ = std::fs::File::create(&path);
        std::fs::OpenOptions::new().append(true).open(path).ok()
    });
    let mut frames: BTreeMap<u32, Partial> = BTreeMap::new();
    let mut next_expected: Option<u32> = None;
    let mut waiting_key = true;
    let mut gap_since: Option<Instant> = None;
    let mut last_idr: Option<Instant> = None;
    let mut last_stale_check = Instant::now();

    let reset = |frames: &mut BTreeMap<u32, Partial>,
                 next_expected: &mut Option<u32>,
                 waiting_key: &mut bool,
                 gap_since: &mut Option<Instant>,
                 last_idr: &mut Option<Instant>| {
        frames.clear();
        *next_expected = None;
        *waiting_key = true;
        *gap_since = None;
        request_idr(&conn, last_idr);
    };

    loop {
        if conn.closed.load(Ordering::Relaxed) {
            break;
        }
        match session.recv_datagram_timeout(Duration::from_millis(2)) {
            Ok(Some(buf)) => {
                if !decoder_ready.load(Ordering::Relaxed) {
                    continue;
                }
                let Some(header) = video::Header::decode(&buf) else {
                    continue;
                };
                if let Some(expected) = next_expected {
                    // A late fragment of a frame that has already been
                    // emitted can never help; ignore it.
                    if header.frame_id < expected {
                        continue;
                    }
                }
                if waiting_key && !header.is_keyframe() {
                    continue;
                }
                if frames.len() >= 8 && !frames.contains_key(&header.frame_id) {
                    reset(
                        &mut frames,
                        &mut next_expected,
                        &mut waiting_key,
                        &mut gap_since,
                        &mut last_idr,
                    );
                    continue;
                }
                let partial = frames
                    .entry(header.frame_id)
                    .or_insert_with(|| Partial::new(header.frag_count, header.ts_us, header.is_keyframe()));
                partial.fill(header.frag_idx as usize, buf[video::HEADER_LEN..].to_vec());
            }
            Ok(None) => {}
            Err(e) => {
                eprintln!("lgx-client: video datagrams: {e}");
                break;
            }
        }

        let now = Instant::now();
        if now.duration_since(last_stale_check) >= Duration::from_millis(2) {
            last_stale_check = now;
            // A frame that stopped receiving fragments is lost; newer frames
            // cannot be decoded without it, so resync to the next keyframe.
            let stale = frames
                .values()
                .any(|p| !p.complete() && now.duration_since(p.last_rx) > Duration::from_millis(15));
            if stale {
                reset(
                    &mut frames,
                    &mut next_expected,
                    &mut waiting_key,
                    &mut gap_since,
                    &mut last_idr,
                );
            }
        }

        // Accept a complete keyframe first after a loss or at startup.
        if waiting_key {
            let key_id = frames
                .iter()
                .find(|(_, p)| p.complete() && p.keyframe)
                .map(|(&id, _)| id);
            if let Some(id) = key_id {
                frames.retain(|&k, _| k >= id);
                let done = frames.remove(&id).expect("present keyframe");
                gap_since = None;
                let ts = done.ts;
                let au = done.into_au();
                if let Some(Some(file)) = dump.as_mut() {
                    let _ = std::io::Write::write_all(file, &au);
                }
                conn.bytes.fetch_add(au.len() as u64, Ordering::Relaxed);
                conn.videos.fetch_add(1, Ordering::Relaxed);
                let chunk = Chunk {
                    data: au,
                    off: 0,
                    at: Instant::now(),
                    capture_us: ts,
                };
                let evicted = video.push(chunk);
                waiting_key = false;
                next_expected = Some(id.wrapping_add(1));
                if evicted {
                    reset(
                        &mut frames,
                        &mut next_expected,
                        &mut waiting_key,
                        &mut gap_since,
                        &mut last_idr,
                    );
                }
            }
        }
        if !waiting_key {
            while let Some(expected) = next_expected {
                match frames.get(&expected) {
                    Some(p) if p.complete() => {
                        let done = frames.remove(&expected).expect("present");
                        gap_since = None;
                        let ts = done.ts;
                        let au = done.into_au();
                        if let Some(Some(file)) = dump.as_mut() {
                            let _ = std::io::Write::write_all(file, &au);
                        }
                        conn.bytes.fetch_add(au.len() as u64, Ordering::Relaxed);
                        conn.videos.fetch_add(1, Ordering::Relaxed);
                        let chunk = Chunk {
                            data: au,
                            off: 0,
                            at: Instant::now(),
                            capture_us: ts,
                        };
                        let evicted = video.push(chunk);
                        next_expected = Some(expected.wrapping_add(1));
                        if evicted {
                            reset(
                                &mut frames,
                                &mut next_expected,
                                &mut waiting_key,
                                &mut gap_since,
                                &mut last_idr,
                            );
                            break;
                        }
                    }
                    Some(_) => {
                        gap_since = None;
                        break;
                    }
                    None => {
                        let newer = frames.keys().any(|&id| id > expected);
                        if newer {
                            let since = *gap_since.get_or_insert_with(Instant::now);
                            if since.elapsed() > Duration::from_millis(15) {
                                reset(
                                    &mut frames,
                                    &mut next_expected,
                                    &mut waiting_key,
                                    &mut gap_since,
                                    &mut last_idr,
                                );
                            }
                        } else {
                            gap_since = None;
                        }
                        break;
                    }
                }
            }
        }
    }
    conn.closed.store(true, Ordering::Relaxed);
    video.close();
}

fn reader(
    secure: Arc<Secure>,
    conn: Arc<Conn>,
    last_remote: Arc<Mutex<String>>,
    clipboard: ClipPolicy,
) {
    // Incoming file clipboard transfer.
    let mut incoming_file: Option<(String, u64, Vec<u8>)> = None;
    loop {
        let (m, payload) = match secure.recv_msg_raw() {
            Ok(v) => v,
            Err(e) => {
                eprintln!("lgx-client: reader: {e}");
                break;
            }
        };
        let body = &payload[secure::MSG_HEADER..];
        match m.typ {
            msg::RESIZE => {
                // The encoder was rebuilt for a new display mode; the user
                // decides whether the window follows it.
                let w = m.a.max(0) as u32;
                let h = m.b.max(0) as u32;
                if w > 0 && h > 0 {
                    *conn.resize.lock().unwrap() = Some((w, h, m.code as u32));
                }
            }
            msg::CLIP_DATA_HTML => {
                if !clipboard.allows(body.len()) {
                    continue;
                }
                if let Some((html, text)) = lgx_proto::decode_rich(body) {
                    if clipboard.rich {
                        *last_remote.lock().unwrap() =
                            crate::clip::signature(&crate::clip::Clip::Rich {
                                html: html.clone(),
                                text: text.clone(),
                            });
                        if let Err(e) = crate::clip::set_rich(&html, &text) {
                            eprintln!("lgx-client: rich clipboard: {e}");
                        }
                    } else if !text.is_empty() {
                        *last_remote.lock().unwrap() = text.clone();
                        if let Err(e) = crate::clip::set_text(&text) {
                            eprintln!("lgx-client: wl-copy: {e}");
                        }
                    }
                }
            }
            msg::PONG => {
                if body.len() >= 8 {
                    if let Ok(bytes) = body[..8].try_into() {
                        conn.clock_reply(u64::from_le_bytes(bytes));
                    }
                }
            }
            msg::CURSOR_LOCAL => {
                conn.local_cursor
                    .store(m.a != 0, std::sync::atomic::Ordering::Relaxed);
            }
            msg::CURSOR_IMAGE => {
                if let Some(shape) = CursorShape::parse(body) {
                    if conn.cursor_hidden.swap(false, std::sync::atomic::Ordering::Relaxed) {
                        eprintln!("lgx-client: guest cursor visible");
                    }
                    *conn.cursor.lock().unwrap() = Some(shape);
                }
            }
            msg::CURSOR_HIDDEN => {
                eprintln!("lgx-client: guest cursor hidden");
                conn.cursor_hidden
                    .store(true, std::sync::atomic::Ordering::Relaxed);
            }
            msg::CLIP_DATA => {
                if !clipboard.allows(body.len()) {
                    continue;
                }
                let text = String::from_utf8_lossy(body).to_string();
                *last_remote.lock().unwrap() = text.clone();
                if let Err(e) = crate::clip::set_text(&text) {
                    eprintln!("lgx-client: wl-copy: {e}");
                }
            }
            msg::FILE_BEGIN => {
                eprintln!("lgx-client: file begin ({} bytes)", body.len());
                if !clipboard.enabled {
                    incoming_file = None;
                    continue;
                }
                match file::decode_begin(body) {
                    Some((name, size)) if size <= file::MAX_BYTES => {
                        incoming_file = Some((name, size, Vec::new()));
                    }
                    _ => incoming_file = None,
                }
            }
            msg::FILE_DATA => {
                let Some((_, size, data)) = incoming_file.as_mut() else {
                    continue;
                };
                if data.len() as u64 + body.len() as u64 > *size {
                    incoming_file = None;
                    continue;
                }
                data.extend_from_slice(body);
            }
            msg::FILE_END => {
                let Some((name, size, data)) = incoming_file.take() else {
                    continue;
                };
                if data.len() as u64 != size {
                    continue;
                }
                eprintln!("lgx-client: file end {} ({} bytes)", name, data.len());
                if let Some(sig) = Some(crate::clip::signature(&crate::clip::Clip::File {
                    name: name.clone(),
                    data: data.clone(),
                })) {
                    *last_remote.lock().unwrap() = sig;
                }
                if let Err(e) = crate::clip::set_file(&name, &data) {
                    eprintln!("lgx-client: file clipboard: {e}");
                }
            }
            _ => {}
        }
    }
    conn.closed.store(true, Ordering::Relaxed);
}

/// Frames buffered between the reader and the decoder. Six frames at 120 Hz
/// bound the extra latency to ~50 ms.
/// True when an Annex-B access unit contains an HEVC IDR NAL (type 19 or 20).
fn is_idr(data: &[u8]) -> bool {
    let mut i = 0;
    while i + 4 < data.len() {
        if data[i] == 0 && data[i + 1] == 0 {
            if data[i + 2] == 1 {
                let t = (data[i + 3] >> 1) & 0x3f;
                if t == 19 || t == 20 {
                    return true;
                }
                i += 3;
                continue;
            }
            if data[i + 2] == 0 && data[i + 3] == 1 {
                let t = (data[i + 4] >> 1) & 0x3f;
                if t == 19 || t == 20 {
                    return true;
                }
                i += 4;
                continue;
            }
        }
        i += 1;
    }
    false
}

pub const VIDEO_QUEUE: usize = 20;

/// Bounded queue of access units between the reader and the decoder.
///
/// The newest frame wins: when the decoder falls behind, the oldest queued
/// access unit is evicted instead of blocking the reader or dropping the new
/// frame until a keyframe (a deep burst, like ScreenCaptureKit produces, then
/// freezes the picture for a GOP). The evicted reference chain shows up as a
/// short artifact and the reader asks for an IDR immediately.
pub struct ChunkQueue {
    inner: std::sync::Mutex<QueueState>,
    cv: std::sync::Condvar,
}

/// Access units dropped by any queue because the decoder fell behind.
static EVICTED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn evicted_total() -> u64 {
    EVICTED.load(std::sync::atomic::Ordering::Relaxed)
}

struct QueueState {
    items: std::collections::VecDeque<Chunk>,
    capacity: usize,
    closed: bool,
    /// Set when a unit had to be evicted: the reference chain is broken, so
    /// the consumer resumes at the next keyframe instead of feeding frames
    /// whose references are gone (libavcodec drops those silently).
    resync: bool,
}

impl ChunkQueue {
    pub fn new(capacity: usize) -> Self {
        Self {
            inner: std::sync::Mutex::new(QueueState {
                items: std::collections::VecDeque::with_capacity(capacity.max(2)),
                capacity: capacity.max(2),
                closed: false,
                resync: false,
            }),
            cv: std::sync::Condvar::new(),
        }
    }

    /// Enqueue an access unit, evicting the oldest when the queue is full.
    /// Returns true when something had to be dropped.
    pub fn push(&self, chunk: Chunk) -> bool {
        let mut g = self.inner.lock().unwrap();
        let mut dropped = false;
        while g.items.len() >= g.capacity {
            g.items.pop_front();
            dropped = true;
        }
        if dropped {
            EVICTED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            g.resync = true;
        }
        g.items.push_back(chunk);
        drop(g);
        self.cv.notify_one();
        dropped
    }

    /// Blocking pop; `None` once the queue is closed and drained.
    pub fn pop(&self) -> Option<Chunk> {
        let mut g = self.inner.lock().unwrap();
        loop {
            while let Some(chunk) = g.items.pop_front() {
                if g.resync {
                    if !is_idr(&chunk.data[chunk.off..]) {
                        continue;
                    }
                    g.resync = false;
                }
                return Some(chunk);
            }
            if g.closed {
                return None;
            }
            g = self.cv.wait(g).unwrap();
        }
    }

    /// Wake the decoder so it can exit.
    pub fn close(&self) {
        self.inner.lock().unwrap().closed = true;
        self.cv.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_image_payload_is_validated() {
        let mut payload = Vec::new();
        payload.extend_from_slice(&2u32.to_le_bytes());
        payload.extend_from_slice(&1u32.to_le_bytes());
        payload.extend_from_slice(&1i32.to_le_bytes());
        payload.extend_from_slice(&0i32.to_le_bytes());
        payload.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        let shape = CursorShape::parse(&payload).expect("valid shape");
        assert_eq!((shape.width, shape.height), (2, 1));
        assert_eq!((shape.hot_x, shape.hot_y), (1, 0));
        assert_eq!(shape.rgba.len(), 8);
        let mut bad = payload.clone();
        bad.pop();
        assert!(CursorShape::parse(&bad).is_none());
        let mut bad_hotspot = payload.clone();
        bad_hotspot[8..12].copy_from_slice(&2i32.to_le_bytes());
        assert!(CursorShape::parse(&bad_hotspot).is_none());
    }

    #[test]
    fn clipboard_policy_limits() {
        let mut p = ClipPolicy::default();
        assert!(p.allows(1024));
        assert!(!p.allows(1024 * 1024 + 1));
        p.max_bytes = 0;
        assert!(p.allows(usize::MAX));
        p.enabled = false;
        assert!(!p.allows(1));
    }
}
