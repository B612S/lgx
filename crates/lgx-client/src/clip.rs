//! Host clipboard.
//!
//! Linux uses `wl-clipboard-rs` (event-driven watcher, rich text and file
//! offers). macOS and Windows talk to the native clipboard through a small
//! `lgx-pb` helper process so the Rust client does not have to bind
//! NSPasteboard or the Win32 clipboard. Both sides speak the length-framed
//! record protocol the macOS server already uses:
//!
//!   u32 big-endian payload length, u8 kind, payload
//!
//! Kind 1 is UTF-8 text, 2 is the protocol rich payload (HTML length + HTML +
//! plain text) and 3 is a file record (name length + name + size + bytes).
//! Kind 4 asks the helper to publish the current clipboard immediately; the
//! client uses it for its initial offer.

use lgx_proto::file as proto_file;

#[derive(Clone, Debug)]
pub enum Clip {
    Text(String),
    Rich { html: String, text: String },
    File { name: String, data: Vec<u8> },
}

fn fnv(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in data {
        h ^= *b as u64;
        h = h.wrapping_mul(0x1000_0000_01b3);
    }
    h
}

pub fn signature(c: &Clip) -> String {
    match c {
        Clip::Text(t) => format!("t:{t}"),
        Clip::Rich { html, text } => format!("h:{html}{text}"),
        Clip::File { name, data } => {
            format!("f:{}:{}:{:016x}", name, data.len(), fnv(data))
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::fs;
    use std::io::{self, Read, Write};
    use std::path::PathBuf;
    use std::process;
    use std::process::{Command, Stdio};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use wl_clipboard_rs::{paste, watch};

    pub fn set_text(text: &str) -> io::Result<()> {
        let mut child = Command::new("wl-copy")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(text.as_bytes())?;
        }
        child.wait()?;
        Ok(())
    }

    pub fn set_rich(html: &str, text: &str) -> io::Result<()> {
        use wl_clipboard_rs::copy::{copy_multi, MimeSource, MimeType, Options, Source};
        // Plain text must be the first text source: wl-clipboard-rs uses it
        // for the additional text MIME fallbacks. HTML comes second.
        let sources = vec![
            MimeSource {
                source: Source::Bytes(text.as_bytes().to_vec().into()),
                mime_type: MimeType::Text,
            },
            MimeSource {
                source: Source::Bytes(html.as_bytes().to_vec().into()),
                mime_type: MimeType::Specific("text/html".to_string()),
            },
        ];
        copy_multi(Options::new(), sources)
            .map_err(|e| io::Error::other(format!("wl-copy rich: {e}")))
    }

    fn clipboard_cache() -> PathBuf {
        crate::platform::cache_dir().join("clipboard")
    }

    /// Publishes one regular file on the Wayland clipboard as a file URL. The
    /// file manager reads the URI path, so the temp file must outlive this call.
    pub fn set_file(name: &str, data: &[u8]) -> io::Result<()> {
        if data.len() as u64 > proto_file::MAX_BYTES {
            return Err(io::Error::other("file clipboard exceeds the size limit"));
        }
        let name = proto_file::sanitize_name(name)
            .ok_or_else(|| io::Error::other("invalid clipboard file name"))?;
        let root = clipboard_cache();
        fs::create_dir_all(&root)?;
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = root.join(format!("clip-{stamp}-{}", process::id()));
        fs::create_dir_all(&dir)?;
        let path = dir.join(&name);
        fs::write(&path, data)?;
        // Drop older temp copies; the current clipboard keeps only its own dir.
        if let Ok(entries) = fs::read_dir(&root) {
            for entry in entries.flatten() {
                if entry.path() != dir {
                    let _ = fs::remove_dir_all(entry.path());
                }
            }
        }
        let uri = format!(
            "file://{}",
            percent_encode(path.as_os_str().as_encoded_bytes())
        );
        let uri_list = format!("{uri}\r\n");
        let gnome = format!("copy\n{uri}\r\n");
        use wl_clipboard_rs::copy::{copy_multi, MimeSource, MimeType, Options, Source};
        let sources = vec![
            MimeSource {
                source: Source::Bytes(uri_list.into_bytes().into()),
                mime_type: MimeType::Specific("text/uri-list".to_string()),
            },
            MimeSource {
                source: Source::Bytes(gnome.into_bytes().into()),
                mime_type: MimeType::Specific("x-special/gnome-copied-files".to_string()),
            },
        ];
        // copy_multi serves the selection until it is replaced; do not block the
        // video reader thread.
        std::thread::spawn(move || {
            if let Err(e) = copy_multi(Options::new(), sources) {
                eprintln!("lgx: file clipboard: {e}");
            }
        });
        Ok(())
    }

    fn percent_decode(text: &str) -> Option<Vec<u8>> {
        let bytes = text.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' {
                if i + 2 >= bytes.len() {
                    return None;
                }
                let hi = (bytes[i + 1] as char).to_digit(16)?;
                let lo = (bytes[i + 2] as char).to_digit(16)?;
                out.push((hi * 16 + lo) as u8);
                i += 3;
            } else {
                out.push(bytes[i]);
                i += 1;
            }
        }
        Some(out)
    }

    fn percent_encode(bytes: &[u8]) -> String {
        let mut out = String::with_capacity(bytes.len());
        for b in bytes {
            let c = *b;
            if c.is_ascii_alphanumeric() || matches!(c, b'/' | b'-' | b'.' | b'_' | b'~') {
                out.push(c as char);
            } else {
                out.push_str(&format!("%{c:02X}"));
            }
        }
        out
    }

    fn uri_to_path(uri: &str) -> Option<PathBuf> {
        let rest = uri.strip_prefix("file://")?;
        let path = if rest.starts_with('/') {
            rest.to_string()
        } else {
            let slash = rest.find('/')?;
            format!("/{}", &rest[slash + 1..])
        };
        let bytes = percent_decode(&path)?;
        let text = String::from_utf8(bytes).ok()?;
        Some(PathBuf::from(text))
    }

    /// One regular file from a `text/uri-list` or GNOME copied-files payload.
    fn file_from_uri_text(text: &str) -> Option<Clip> {
        let mut uris: Vec<&str> = Vec::new();
        for line in text.lines() {
            let line = line.trim_end_matches('\r').trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if line == "copy" || line == "cut" {
                continue;
            }
            if line.starts_with("file://") {
                uris.push(line);
            }
        }
        // Multiple files are intentionally not turned into one; the local
        // clipboard stays intact instead of becoming a text file.
        if uris.len() != 1 {
            return None;
        }
        let path = uri_to_path(uris[0])?;
        let metadata = fs::metadata(&path).ok()?;
        if !metadata.is_file() || metadata.len() > proto_file::MAX_BYTES {
            return None;
        }
        let data = fs::read(&path).ok()?;
        let name = path.file_name()?.to_str()?.to_string();
        Some(Clip::File { name, data })
    }

    fn read_offer(mime_types: &[String], offer: &mut watch::Offer<'_>) -> Option<Clip> {
        fn read(offer: &mut watch::Offer<'_>, mime: &str) -> Option<String> {
            let mut pipe = offer.receive(mime).ok()?;
            let mut text = String::new();
            pipe.read_to_string(&mut text).ok()?;
            Some(text)
        }
        // A file offer must never fall through to text: that is what turned a
        // copied file into a text file in the other direction.
        for mime in ["text/uri-list", "x-special/gnome-copied-files"] {
            if mime_types.iter().any(|m| m == mime) {
                if let Some(text) = read(offer, mime) {
                    if let Some(clip) = file_from_uri_text(&text) {
                        return Some(clip);
                    }
                    eprintln!("lgx: file clipboard offer could not be parsed");
                }
                return None;
            }
        }
        if let Some(html_mime) = mime_types.iter().find(|m| m.starts_with("text/html")) {
            if let Some(html) = read(offer, html_mime) {
                if !html.is_empty() {
                    let text = ["text/plain;charset=utf-8", "text/plain"]
                        .iter()
                        .find_map(|m| read(offer, m))
                        .unwrap_or_default();
                    return Some(Clip::Rich { html, text });
                }
            }
        }
        for mime in ["text/plain;charset=utf-8", "text/plain"] {
            if let Some(text) = read(offer, mime) {
                if !text.is_empty() {
                    return Some(Clip::Text(text));
                }
            }
        }
        None
    }

    /// Event-driven clipboard watcher. The first event may be skipped on the
    /// server so an old guest clipboard cannot overwrite the host on connect.
    pub fn watch(mut on_clip: impl FnMut(Clip) + Send + 'static, send_initial: bool) {
        std::thread::Builder::new()
            .name("lgx-clip-watch".into())
            .spawn(move || {
                let mut watcher = match watch::Watcher::new(
                    watch::ClipboardType::Regular,
                    paste::Seat::Unspecified,
                ) {
                    Ok(w) => w,
                    Err(e) => {
                        eprintln!("lgx: clipboard watcher: {e}");
                        return;
                    }
                };
                let mut first = true;
                loop {
                    match watcher.next_event() {
                        Ok(Some(watch::ClipboardEvent::Changed {
                            mime_types,
                            mut offer,
                            ..
                        })) => {
                            let initial = first;
                            first = false;
                            if initial && !send_initial {
                                continue;
                            }
                            if let Some(clip) = read_offer(&mime_types, &mut offer) {
                                on_clip(clip);
                            }
                        }
                        Ok(Some(watch::ClipboardEvent::Cleared { .. })) => {}
                        Ok(None) => break,
                        Err(e) => {
                            eprintln!("lgx: clipboard watcher: {e}");
                            std::thread::sleep(Duration::from_secs(1));
                        }
                    }
                }
            })
            .ok();
    }
}

#[cfg(target_os = "linux")]
pub use linux::{set_file, set_rich, set_text, watch};

#[cfg(not(target_os = "linux"))]
mod helper {
    use super::*;
    use std::io::{self, BufReader, Read, Write};
    use std::path::PathBuf;
    use std::process::{ChildStdin, Command, Stdio};
    use std::sync::{Mutex, OnceLock};

    fn stdin_slot() -> &'static Mutex<Option<ChildStdin>> {
        static STDIN: OnceLock<Mutex<Option<ChildStdin>>> = OnceLock::new();
        STDIN.get_or_init(|| Mutex::new(None))
    }

    fn helper_name() -> &'static str {
        if cfg!(target_os = "windows") {
            "lgx-pb.exe"
        } else {
            "lgx-pb"
        }
    }

    fn helper_path() -> Option<PathBuf> {
        if let Ok(exe) = std::env::current_exe() {
            let sibling = exe.with_file_name(helper_name());
            if sibling.is_file() {
                return Some(sibling);
            }
        }
        let path = std::env::var_os("PATH")?;
        for dir in std::env::split_paths(&path) {
            let candidate = dir.join(helper_name());
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        None
    }

    fn write_frame(out: &mut impl Write, kind: u8, payload: &[u8]) -> io::Result<()> {
        out.write_all(&(payload.len() as u32).to_be_bytes())?;
        out.write_all(&[kind])?;
        out.write_all(payload)?;
        out.flush()
    }

    fn send(kind: u8, payload: &[u8]) -> io::Result<()> {
        let mut guard = stdin_slot().lock().unwrap();
        let Some(stdin) = guard.as_mut() else {
            return Err(io::Error::other("clipboard helper is not running"));
        };
        write_frame(stdin, kind, payload)
    }

    pub fn set_text(text: &str) -> io::Result<()> {
        send(1, text.as_bytes())
    }

    pub fn set_rich(html: &str, text: &str) -> io::Result<()> {
        let payload = lgx_proto::encode_rich(html, text);
        send(2, &payload)
    }

    pub fn set_file(name: &str, data: &[u8]) -> io::Result<()> {
        if data.len() as u64 > proto_file::MAX_BYTES {
            return Err(io::Error::other("file clipboard exceeds the size limit"));
        }
        let name = proto_file::sanitize_name(name)
            .ok_or_else(|| io::Error::other("invalid clipboard file name"))?;
        let record = proto_file::encode_record(&name, data);
        send(3, &record)
    }

    /// The helper polls the native clipboard and sends one record per change.
    /// Kind 4 makes it publish the current contents right away, which is how
    /// the client offers its local clipboard when a session starts.
    pub fn watch(mut on_clip: impl FnMut(Clip) + Send + 'static, send_initial: bool) {
        std::thread::Builder::new()
            .name("lgx-clip-watch".into())
            .spawn(move || {
                let Some(path) = helper_path() else {
                    eprintln!(
                        "lgx-client: clipboard helper not found ({})",
                        helper_name()
                    );
                    return;
                };
                let mut cmd = Command::new(&path);
                cmd.stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::inherit());
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt;
                    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                    cmd.creation_flags(CREATE_NO_WINDOW);
                }
                let mut child = match cmd.spawn() {
                    Ok(c) => c,
                    Err(e) => {
                        eprintln!(
                            "lgx-client: cannot start clipboard helper {}: {e}",
                            path.display()
                        );
                        return;
                    }
                };
                *stdin_slot().lock().unwrap() = child.stdin.take();
                if send_initial {
                    let _ = send(4, &[]);
                }
                let Some(stdout) = child.stdout.take() else {
                    return;
                };
                let mut reader = BufReader::new(stdout);
                loop {
                    let mut len = [0u8; 4];
                    if reader.read_exact(&mut len).is_err() {
                        break;
                    }
                    let n = u32::from_be_bytes(len) as usize;
                    if n == 0 || n > 32 * 1024 * 1024 {
                        break;
                    }
                    let mut kind = [0u8; 1];
                    if reader.read_exact(&mut kind).is_err() {
                        break;
                    }
                    let mut payload = vec![0u8; n];
                    if reader.read_exact(&mut payload).is_err() {
                        break;
                    }
                    let clip = match kind[0] {
                        1 => {
                            let text = String::from_utf8_lossy(&payload).into_owned();
                            (!text.is_empty()).then_some(Clip::Text(text))
                        }
                        2 => lgx_proto::decode_rich(&payload).map(|(html, text)| Clip::Rich {
                            html,
                            text,
                        }),
                        3 => proto_file::decode_record(&payload)
                            .map(|(name, data)| Clip::File { name, data }),
                        _ => None,
                    };
                    if let Some(clip) = clip {
                        on_clip(clip);
                    }
                }
                *stdin_slot().lock().unwrap() = None;
                let _ = child.wait();
            })
            .ok();
    }
}

#[cfg(not(target_os = "linux"))]
pub use helper::{set_file, set_rich, set_text, watch};
