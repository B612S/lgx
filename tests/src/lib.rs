//! Shared helpers for the lgx integration tests.

use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;

use lgx_proto::pipe::{pipe_pair, PipeStream};
use lgx_proto::secure::{self, Secure, Stream};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// A temporary directory removed when the test ends.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> Self {
        let n = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path = env::temp_dir().join(format!(
            "lgx-test-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Sets an environment variable and restores the previous value on drop.
pub struct EnvVar {
    key: &'static str,
    old: Option<OsString>,
}

impl EnvVar {
    pub fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let old = env::var_os(key);
        env::set_var(key, value);
        Self { key, old }
    }
}

impl Drop for EnvVar {
    fn drop(&mut self) {
        match self.old.take() {
            Some(value) => env::set_var(self.key, value),
            None => env::remove_var(self.key),
        }
    }
}

/// A connected in-memory client/server stream pair for the secure-layer
/// tests. Production uses QUIC; this is the test-only `Stream` implementation.
pub fn raw_pair() -> (PipeStream, PipeStream) {
    pipe_pair()
}

/// Runs the secure handshake for a client and a server over an in-memory pipe.
/// With `id`, the public client-id frame is exchanged first (as on the wire).
pub fn handshake_pair(id: Option<&str>, token: &str) -> (Secure, Secure) {
    let (client_stream, server_stream) = pipe_pair();
    let token_owned = token.to_string();
    let server_token = token_owned.clone();
    let client_id = id.map(str::to_string);
    let server_id = client_id.clone();
    let server_thread = thread::spawn(move || {
        let mut stream = server_stream;
        if let Some(expected) = server_id {
            let got = secure::server_read_id(&mut stream).expect("server read id");
            assert_eq!(got, expected);
        }
        secure::server_handshake(Box::new(stream), &server_token).expect("server handshake")
    });
    let client = match client_id.as_deref() {
        Some(id) => {
            secure::client_handshake_id(Box::new(client_stream), id, &token_owned).expect("client handshake")
        }
        None => {
            secure::client_handshake(Box::new(client_stream), &token_owned).expect("client handshake")
        }
    };
    let server = server_thread.join().expect("server thread");
    (client, server)
}

/// Runs the handshake with different tokens for the two ends; the exchange
/// itself succeeds (the token only enters the HKDF), and the first record then
/// fails to authenticate.
pub fn handshake_pair_tokens(client_token: &str, server_token: &str) -> (Secure, Secure) {
    let (client_stream, server_stream) = pipe_pair();
    let server_token = server_token.to_string();
    let server_thread = thread::spawn(move || {
        secure::server_handshake(Box::new(server_stream), &server_token).expect("server handshake")
    });
    let client =
        secure::client_handshake(Box::new(client_stream), client_token).expect("client handshake");
    let server = server_thread.join().expect("server thread");
    (client, server)
}

/// A stream that flips one client-to-server byte at a fixed offset after the
/// handshake. Used to prove the record layer rejects tampering.
struct TamperStream {
    inner: PipeStream,
    offset: Arc<AtomicUsize>,
    flip_at: usize,
    flipped: Arc<AtomicBool>,
}

impl TamperStream {
    fn new(inner: PipeStream, flip_at: usize) -> Self {
        Self {
            inner,
            offset: Arc::new(AtomicUsize::new(0)),
            flip_at,
            flipped: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl Clone for TamperStream {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            offset: Arc::clone(&self.offset),
            flip_at: self.flip_at,
            flipped: Arc::clone(&self.flipped),
        }
    }
}

impl Read for TamperStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

impl Write for TamperStream {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let mut bytes = data.to_vec();
        let offset = self.offset.load(Ordering::SeqCst);
        if !self.flipped.load(Ordering::SeqCst)
            && self.flip_at >= offset
            && self.flip_at - offset < bytes.len()
        {
            bytes[self.flip_at - offset] ^= 0x40;
            self.flipped.store(true, Ordering::SeqCst);
        }
        let n = self.inner.write(&bytes)?;
        self.offset.fetch_add(n, Ordering::SeqCst);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl Stream for TamperStream {
    fn try_clone_stream(&self) -> io::Result<Box<dyn Stream>> {
        Ok(Box::new(self.clone()))
    }

    fn set_read_timeout(&self, timeout: Option<std::time::Duration>) -> io::Result<()> {
        self.inner.set_read_timeout(timeout)
    }

    fn set_write_timeout(&self, timeout: Option<std::time::Duration>) -> io::Result<()> {
        self.inner.set_write_timeout(timeout)
    }

    fn shutdown_stream(&self) {
        self.inner.shutdown_stream();
    }
}

/// Corrupts exactly one byte of the client-to-server stream after the
/// handshake and returns both ends. The byte is flipped after `flip_at` bytes
/// of the client direction, which must be past the handshake frames.
pub fn handshake_pair_tampered(token: &str, flip_at: usize) -> (Secure, Secure) {
    let (client_stream, server_stream) = pipe_pair();
    let token_owned = token.to_string();
    let server = thread::spawn(move || {
        secure::server_handshake(Box::new(server_stream), &token_owned).expect("server handshake")
    });
    let client = secure::client_handshake(
        Box::new(TamperStream::new(client_stream, flip_at)),
        token,
    )
    .expect("client handshake");
    let server = server.join().expect("server thread");
    (client, server)
}

/// A reader that returns one byte per call, exercising `read_exact`.
pub struct OneByteReader<R>(pub R);

impl<R: Read> Read for OneByteReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        self.0.read(&mut buf[..1])
    }
}

/// Frame bytes for a raw client-id frame (u32 LE length + payload).
pub fn id_frame(id: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + id.len());
    out.extend_from_slice(&(id.len() as u32).to_le_bytes());
    out.extend_from_slice(id);
    out
}

/// Convenience for tests that need a writable path.
pub fn write_file(path: impl AsRef<Path>, contents: &[u8]) {
    if let Some(dir) = path.as_ref().parent() {
        fs::create_dir_all(dir).expect("mkdir");
    }
    fs::write(path, contents).expect("write");
}
