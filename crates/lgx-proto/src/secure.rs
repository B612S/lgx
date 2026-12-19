//! Mandatory authenticated encryption for every lgx connection.
//!
//! QUIC is the transport; this module runs the existing X25519/AES-GCM
//! application-layer handshake inside the QUIC control stream. QUIC TLS uses an
//! ephemeral self-signed certificate and the client does not pin it, so the
//! token (or the one-time pairing code) remains the actual identity and
//! authentication secret. A recorded record cannot be decrypted without it.
//!
//! The transport is abstracted behind [`Stream`] so the same handshake and
//! record layer runs over a QUIC stream (and over an in-memory test stream).
//!
//! AES-GCM is hardware accelerated on x86 (AES-NI/VAES). At the control/audio
//! bitrates the cost is far below the encoder/decoder noise.

use std::io::{self, Read, Write};
use std::io::IoSlice;
use std::sync::Mutex;
use std::time::Duration;

use ring::aead;
use ring::agreement;
use ring::hkdf;
use ring::rand::{SecureRandom, SystemRandom};

use crate::{payload_len, Msg};

const MAGIC: &[u8; 4] = b"LGX1";
const CHUNK: usize = 32 * 1024;
/// Wire header of a [`Msg`]: type, two i32 fields, codec and length.
pub const MSG_HEADER: usize = 12;
const MAX_RECORD: usize = 64 * 1024 * 1024;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// A reliable byte stream carrying the secure record layer. Production uses a
/// QUIC bidirectional stream; the `test-transport` feature (and unit tests)
/// additionally provides an in-memory pipe so the crypto layer can be tested
/// without a network runtime.
pub trait Stream: Read + Write + Send + Sync {
    fn try_clone_stream(&self) -> io::Result<Box<dyn Stream>>;
    fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()>;
    fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()>;
    fn shutdown_stream(&self);
}

struct KeyLen(usize);

impl hkdf::KeyType for KeyLen {
    fn len(&self) -> usize {
        self.0
    }
}

fn crypto_err() -> io::Error {
    io::Error::other("secure channel: crypto failure")
}

fn aead_key(bytes: &[u8; 32]) -> io::Result<aead::LessSafeKey> {
    let key = aead::UnboundKey::new(&aead::AES_256_GCM, bytes).map_err(|_| crypto_err())?;
    Ok(aead::LessSafeKey::new(key))
}

fn random32(rng: &dyn SecureRandom) -> io::Result<[u8; 32]> {
    let mut out = [0u8; 32];
    rng.fill(&mut out).map_err(|_| crypto_err())?;
    Ok(out)
}

fn derive(
    private: agreement::EphemeralPrivateKey,
    peer_public: &[u8],
    token: &str,
    client_pub: &[u8],
    server_pub: &[u8],
    client_random: &[u8],
    server_random: &[u8],
) -> io::Result<([u8; 32], [u8; 32])> {
    let peer = agreement::UnparsedPublicKey::new(&agreement::X25519, peer_public);
    let mut salt = Vec::with_capacity(64);
    salt.extend_from_slice(client_random);
    salt.extend_from_slice(server_random);
    let mut info = Vec::with_capacity(4 + 32 + 32 + 32 + 32);
    info.extend_from_slice(b"lgx transport v1");
    info.extend_from_slice(client_pub);
    info.extend_from_slice(server_pub);
    info.extend_from_slice(client_random);
    info.extend_from_slice(server_random);
    let token = token.as_bytes().to_vec();
    let keys: Result<[u8; 64], ring::error::Unspecified> =
        agreement::agree_ephemeral(private, &peer, |secret| {
        let mut ikm = Vec::with_capacity(secret.len() + token.len());
        ikm.extend_from_slice(secret);
        ikm.extend_from_slice(&token);
        let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, &salt).extract(&ikm);
        let mut out = [0u8; 64];
        prk.expand(&[info.as_slice()], KeyLen(64))
            .and_then(|okm| okm.fill(&mut out))
            .map_err(|_| ring::error::Unspecified)?;
        Ok(out)
        })
        .map_err(|_| crypto_err())?;
    // agree_ephemeral returns Result<R> where R is the closure's return value;
    // our closure is fallible, so flatten the inner Result.
    let keys = keys.map_err(|_| crypto_err())?;
    let mut c2s = [0u8; 32];
    let mut s2c = [0u8; 32];
    c2s.copy_from_slice(&keys[..32]);
    s2c.copy_from_slice(&keys[32..]);
    Ok((c2s, s2c))
}

fn send_frame(stream: &mut dyn Stream, data: &[u8]) -> io::Result<()> {
    if data.len() > 1024 {
        return Err(io::Error::other("secure handshake frame too large"));
    }
    stream.write_all(&(data.len() as u32).to_le_bytes())?;
    stream.write_all(data)
}

fn recv_frame(stream: &mut dyn Stream) -> io::Result<Vec<u8>> {
    let mut len = [0u8; 4];
    stream.read_exact(&mut len)?;
    let n = u32::from_le_bytes(len) as usize;
    if n == 0 || n > 1024 {
        return Err(io::Error::other("bad secure handshake frame"));
    }
    let mut data = vec![0u8; n];
    stream.read_exact(&mut data)?;
    Ok(data)
}

struct SendState {
    stream: Box<dyn Stream>,
    key: aead::LessSafeKey,
    nonce: u64,
    /// Reused per chunk so a 160 fps stream does not allocate per frame.
    buf: Vec<u8>,
}

struct RecvState {
    stream: Box<dyn Stream>,
    key: aead::LessSafeKey,
    nonce: u64,
    buf: Vec<u8>,
}

pub struct Secure {
    send: Mutex<SendState>,
    recv: Mutex<RecvState>,
    /// Raw clone used only for shutdown; taking the send/recv locks here
    /// would deadlock while the reader is blocked in read_exact.
    shutdown: Box<dyn Stream>,
}

impl Secure {
    fn build(stream: Box<dyn Stream>, send_key: [u8; 32], recv_key: [u8; 32]) -> io::Result<Self> {
        stream.set_read_timeout(None)?;
        stream.set_write_timeout(None)?;
        let recv_stream = stream.try_clone_stream()?;
        let shutdown = stream.try_clone_stream()?;
        Ok(Self {
            send: Mutex::new(SendState {
                stream,
                key: aead_key(&send_key)?,
                nonce: 0,
                buf: Vec::with_capacity(CHUNK + 16),
            }),
            recv: Mutex::new(RecvState {
                stream: recv_stream,
                key: aead_key(&recv_key)?,
                nonce: 0,
                buf: Vec::with_capacity(CHUNK + 16),
            }),
            shutdown,
        })
    }

    pub fn send_record(&self, plain: &[u8]) -> io::Result<()> {
        if plain.len() > MAX_RECORD {
            return Err(io::Error::other("secure record too large"));
        }
        let mut st = self
            .send
            .lock()
            .map_err(|_| io::Error::other("secure send lock"))?;
        send_plain_locked(&mut st, plain)
    }

    pub fn recv_record(&self) -> io::Result<Vec<u8>> {
        let mut st = self
            .recv
            .lock()
            .map_err(|_| io::Error::other("secure recv lock"))?;
        // Record length and the first chunk length arrive together, so a
        // single-chunk record (video, input, audio) costs two reads instead
        // of three.
        let mut head = [0u8; 8];
        st.stream.read_exact(&mut head)?;
        let total = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
        if total > MAX_RECORD {
            return Err(io::Error::other("secure record too large"));
        }
        if total == 0 {
            return Ok(Vec::new());
        }
        let mut next_len = [head[4], head[5], head[6], head[7]];
        let mut out = Vec::with_capacity(total);
        let RecvState { stream, key, nonce, buf } = &mut *st;
        let mut idx = 0u32;
        while out.len() < total {
            let ct_len = u32::from_le_bytes(next_len) as usize;
            if ct_len <= 16 || ct_len > CHUNK + 16 {
                return Err(io::Error::other("bad secure chunk"));
            }
            buf.clear();
            buf.resize(ct_len, 0);
            stream.read_exact(buf)?;
            let chunk_len = (ct_len - 16) as u32;
            let mut aad = [0u8; 12];
            aad[..4].copy_from_slice(&(total as u32).to_le_bytes());
            aad[4..8].copy_from_slice(&idx.to_le_bytes());
            aad[8..].copy_from_slice(&chunk_len.to_le_bytes());
            let mut nonce_bytes = [0u8; 12];
            nonce_bytes[4..].copy_from_slice(&nonce.to_be_bytes());
            let pt = key
                .open_in_place(
                    aead::Nonce::assume_unique_for_key(nonce_bytes),
                    aead::Aad::from(&aad),
                    buf,
                )
                .map_err(|_| crypto_err())?;
            if out.len() + pt.len() > total {
                return Err(io::Error::other("bad secure record length"));
            }
            out.extend_from_slice(pt);
            *nonce = nonce.checked_add(1).ok_or_else(crypto_err)?;
            idx += 1;
            if out.len() < total {
                // Only multi-chunk records (clipboard, large payloads) read
                // the following chunk lengths separately.
                stream.read_exact(&mut next_len)?;
            }
        }
        Ok(out)
    }

    pub fn send_msg(&self, m: Msg, payload: &[u8]) -> io::Result<()> {
        let total = MSG_HEADER
            .checked_add(payload.len())
            .ok_or_else(|| io::Error::other("secure record too large"))?;
        if total > MAX_RECORD {
            return Err(io::Error::other("secure record too large"));
        }
        let mut st = self
            .send
            .lock()
            .map_err(|_| io::Error::other("secure send lock"))?;
        if total <= CHUNK {
            // Fast path for video/input/clipboard: build the plaintext in the
            // reusable buffer and seal it in place. Avoids the temporary Vec
            // and the second copy of every frame.
            st.buf.clear();
            st.buf.extend_from_slice(&m.to_bytes());
            st.buf.extend_from_slice(payload);
            let total = st.buf.len() as u32;
            let SendState { stream, key, nonce, buf } = &mut *st;
            let mut aad = [0u8; 12];
            aad[..4].copy_from_slice(&total.to_le_bytes());
            aad[4..8].copy_from_slice(&0u32.to_le_bytes());
            aad[8..].copy_from_slice(&total.to_le_bytes());
            let mut nonce_bytes = [0u8; 12];
            nonce_bytes[4..].copy_from_slice(&nonce.to_be_bytes());
            key.seal_in_place_append_tag(
                aead::Nonce::assume_unique_for_key(nonce_bytes),
                aead::Aad::from(&aad),
                buf,
            )
            .map_err(|_| crypto_err())?;
            *nonce = nonce.checked_add(1).ok_or_else(crypto_err)?;
            write_parts(
                &mut **stream,
                &[&total.to_le_bytes(), &(buf.len() as u32).to_le_bytes(), buf],
            )?;
            Ok(())
        } else {
            let mut plain = Vec::with_capacity(total);
            plain.extend_from_slice(&m.to_bytes());
            plain.extend_from_slice(payload);
            send_plain_locked(&mut st, &plain)
        }
    }

    /// Receives one message and keeps the 12-byte header in front of the
    /// payload, so a 30 KiB video packet is never memmoved. Use
    /// [`MSG_HEADER`] to skip the header.
    pub fn recv_msg_raw(&self) -> io::Result<(Msg, Vec<u8>)> {
        let plain = self.recv_record()?;
        if plain.len() < MSG_HEADER {
            return Err(io::Error::other("short secure message"));
        }
        let mut header = [0u8; MSG_HEADER];
        header.copy_from_slice(&plain[..MSG_HEADER]);
        let m = Msg::from_bytes(&header);
        if payload_len(&m) != plain.len() - MSG_HEADER {
            return Err(io::Error::other("secure message length mismatch"));
        }
        Ok((m, plain))
    }

    /// Receives one message and shifts the payload to the front. Fine for
    /// clipboard and control messages; the video path uses
    /// [`Self::recv_msg_raw`].
    pub fn recv_msg(&self) -> io::Result<(Msg, Vec<u8>)> {
        let (m, mut plain) = self.recv_msg_raw()?;
        plain.drain(..MSG_HEADER);
        Ok((m, plain))
    }

    pub fn send_bytes(&self, bytes: &[u8]) -> io::Result<()> {
        self.send_record(bytes)
    }

    pub fn recv_bytes(&self) -> io::Result<Vec<u8>> {
        self.recv_record()
    }

    pub fn close(&self) {
        self.shutdown.shutdown_stream();
    }

    /// Set a timeout on the receive half. Used before the first AUTH/HELLO so
    /// a peer cannot hold a server thread without sending anything.
    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        let st = self
            .recv
            .lock()
            .map_err(|_| io::Error::other("secure recv lock"))?;
        st.stream.as_ref().set_read_timeout(timeout)
    }
}

fn send_plain_locked(st: &mut SendState, plain: &[u8]) -> io::Result<()> {
    let total = plain.len() as u32;
    if total == 0 {
        // `recv_record` reads the record length and the first chunk length
        // together. An empty record must still write both words (with a zero
        // chunk length) or the next record's length is consumed as the chunk
        // length and the stream desynchronizes.
        use std::io::Write;
        return st.stream.write_all(&[0u8; 8]);
    }
    // The record length and the first chunk share one write.
    let SendState { stream, key, nonce, buf } = &mut *st;
    for (idx, chunk) in plain.chunks(CHUNK).enumerate() {
        let mut aad = [0u8; 12];
        aad[..4].copy_from_slice(&total.to_le_bytes());
        aad[4..8].copy_from_slice(&(idx as u32).to_le_bytes());
        aad[8..].copy_from_slice(&(chunk.len() as u32).to_le_bytes());
        buf.clear();
        buf.extend_from_slice(chunk);
        let mut nonce_bytes = [0u8; 12];
        nonce_bytes[4..].copy_from_slice(&nonce.to_be_bytes());
        key.seal_in_place_append_tag(
            aead::Nonce::assume_unique_for_key(nonce_bytes),
            aead::Aad::from(&aad),
            buf,
        )
        .map_err(|_| crypto_err())?;
        *nonce = nonce.checked_add(1).ok_or_else(crypto_err)?;
        if idx == 0 {
            write_parts(
                &mut **stream,
                &[&total.to_le_bytes(), &(buf.len() as u32).to_le_bytes(), buf],
            )?;
        } else {
            write_parts(&mut **stream, &[&(buf.len() as u32).to_le_bytes(), buf])?;
        }
    }
    Ok(())
}

/// Writes the record length, the chunk lengths and the sealed chunk, using a
/// vectored write where the underlying transport supports one.
fn write_parts(stream: &mut dyn Write, parts: &[&[u8]]) -> io::Result<()> {
    let mut idx = 0;
    let mut off = 0;
    while idx < parts.len() {
        if off >= parts[idx].len() {
            idx += 1;
            off = 0;
            continue;
        }
        let mut bufs = [IoSlice::new(&[]); 4];
        let mut n = 0;
        for (k, part) in parts[idx..].iter().enumerate().take(bufs.len()) {
            let start = if k == 0 { off } else { 0 };
            bufs[n] = IoSlice::new(&part[start..]);
            n += 1;
        }
        let written = stream.write_vectored(&bufs[..n])?;
        if written == 0 {
            return Err(io::Error::from(io::ErrorKind::WriteZero));
        }
        // Rare partial write: advance across the parts.
        let mut left = written;
        while left > 0 && idx < parts.len() {
            let room = parts[idx].len() - off;
            if left < room {
                off += left;
                left = 0;
            } else {
                left -= room;
                idx += 1;
                off = 0;
            }
        }
    }
    Ok(())
}

fn start_handshake(stream: &dyn Stream) -> io::Result<()> {
    stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT))?;
    Ok(())
}

/// Send the public client id before the encrypted handshake. The id is not
/// secret; it selects the per-client token in the server registry.
pub fn client_handshake_id(stream: Box<dyn Stream>, id: &str, token: &str) -> io::Result<Secure> {
    if id.is_empty() || id.len() > 128 || id.bytes().any(|b| !(0x21..=0x7e).contains(&b)) {
        return Err(io::Error::other("bad client id"));
    }
    let mut stream = stream;
    stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT))?;
    send_frame(&mut *stream, id.as_bytes())?;
    client_handshake(stream, token)
}

pub fn server_read_id(stream: &mut dyn Stream) -> io::Result<String> {
    stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    let data = recv_frame(stream)?;
    let id = String::from_utf8(data).map_err(|_| io::Error::other("bad client id"))?;
    if id.is_empty() || id.len() > 128 || id.bytes().any(|b| !(0x21..=0x7e).contains(&b)) {
        return Err(io::Error::other("bad client id"));
    }
    Ok(id)
}

pub fn client_handshake(stream: Box<dyn Stream>, token: &str) -> io::Result<Secure> {
    let mut stream = stream;
    start_handshake(stream.as_ref())?;
    let rng = SystemRandom::new();
    let private = agreement::EphemeralPrivateKey::generate(&agreement::X25519, &rng)
        .map_err(|_| crypto_err())?;
    let client_pub = private
        .compute_public_key()
        .map_err(|_| crypto_err())?
        .as_ref()
        .to_vec();
    let client_random = random32(&rng)?;
    let mut msg = Vec::with_capacity(68);
    msg.extend_from_slice(MAGIC);
    msg.extend_from_slice(&client_pub);
    msg.extend_from_slice(&client_random);
    send_frame(&mut *stream, &msg)?;
    let response = recv_frame(&mut *stream)?;
    if response.len() != 68 || &response[..4] != MAGIC {
        return Err(io::Error::other("bad secure handshake response"));
    }
    let server_pub = &response[4..36];
    let server_random = &response[36..68];
    let (c2s, s2c) = derive(
        private,
        server_pub,
        token,
        &client_pub,
        server_pub,
        &client_random,
        server_random,
    )?;
    Secure::build(stream, c2s, s2c)
}

pub fn server_handshake(stream: Box<dyn Stream>, token: &str) -> io::Result<Secure> {
    let mut stream = stream;
    start_handshake(stream.as_ref())?;
    let request = recv_frame(&mut *stream)?;
    if request.len() != 68 || &request[..4] != MAGIC {
        return Err(io::Error::other("bad secure handshake request"));
    }
    let client_pub = &request[4..36];
    let client_random = &request[36..68];
    let rng = SystemRandom::new();
    let private = agreement::EphemeralPrivateKey::generate(&agreement::X25519, &rng)
        .map_err(|_| crypto_err())?;
    let server_pub = private
        .compute_public_key()
        .map_err(|_| crypto_err())?
        .as_ref()
        .to_vec();
    let server_random = random32(&rng)?;
    let (c2s, s2c) = derive(
        private,
        client_pub,
        token,
        client_pub,
        &server_pub,
        client_random,
        &server_random,
    )?;
    let mut response = Vec::with_capacity(68);
    response.extend_from_slice(MAGIC);
    response.extend_from_slice(&server_pub);
    response.extend_from_slice(&server_random);
    send_frame(&mut *stream, &response)?;
    Secure::build(stream, s2c, c2s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::msg;
    use crate::pipe::pipe_pair;

    #[test]
    fn roundtrip() {
        let (client_stream, server_stream) = pipe_pair();
        let server = std::thread::spawn(move || {
            let secure = server_handshake(Box::new(server_stream), "test-token").unwrap();
            let (m, p) = secure.recv_msg().unwrap();
            assert_eq!(m.typ, 1);
            assert_eq!(p, b"hello");
            secure.send_msg(Msg::new(msg::CLIP_DATA, 0, 5, 0), b"world").unwrap();
        });
        let secure = client_handshake(Box::new(client_stream), "test-token").unwrap();
        secure.send_msg(Msg::new(1, 0, 5, 0), b"hello").unwrap();
        let (m, p) = secure.recv_msg().unwrap();
        assert_eq!(m.typ, msg::CLIP_DATA);
        assert_eq!(p, b"world");
        server.join().unwrap();
    }

    /// The video path reads the header and payload from one buffer, so the
    /// framing must stay identical to what `send_msg` wrote.
    #[test]
    fn raw_receive_keeps_the_header_in_front() {
        let (client_stream, server_stream) = pipe_pair();
        let server = std::thread::spawn(move || {
            let secure = server_handshake(Box::new(server_stream), "raw-token").unwrap();
            let (m, buf) = secure.recv_msg_raw().unwrap();
            assert_eq!(m.typ, msg::CLIP_DATA);
            assert_eq!(&buf[..MSG_HEADER], &m.to_bytes());
            assert_eq!(&buf[MSG_HEADER..], b"payload");
            secure.send_bytes(b"done").unwrap();
        });
        let secure = client_handshake(Box::new(client_stream), "raw-token").unwrap();
        secure.send_msg(Msg::new(msg::CLIP_DATA, 0, 7, 0), b"payload").unwrap();
        assert_eq!(secure.recv_bytes().unwrap(), b"done");
        server.join().unwrap();
    }

    #[test]
    fn large_record_is_chunked() {
        let (client_stream, server_stream) = pipe_pair();
        let server = std::thread::spawn(move || {
            let secure = server_handshake(Box::new(server_stream), "large-token").unwrap();
            let (m, p) = secure.recv_msg().unwrap();
            assert_eq!(m.typ, msg::CLIP_DATA);
            assert_eq!(p.len(), 70 * 1024);
            assert!(p.iter().all(|b| *b == 0xAB));
            secure.send_msg(Msg::new(msg::CLIP_DATA, 0, 70 * 1024, 0), &p).unwrap();
        });
        let secure = client_handshake(Box::new(client_stream), "large-token").unwrap();
        let payload = vec![0xAB; 70 * 1024];
        secure.send_msg(Msg::new(msg::CLIP_DATA, 0, 70 * 1024, 0), &payload).unwrap();
        let (m, p) = secure.recv_msg().unwrap();
        assert_eq!(m.typ, msg::CLIP_DATA);
        assert_eq!(p, payload);
        server.join().unwrap();
    }

    #[test]
    fn wrong_token_is_rejected() {
        let (client_stream, server_stream) = pipe_pair();
        let server = std::thread::spawn(move || {
            let secure = server_handshake(Box::new(server_stream), "server-token").unwrap();
            secure.recv_msg().is_err()
        });
        let secure = client_handshake(Box::new(client_stream), "client-token").unwrap();
        let _ = secure.send_msg(Msg::new(1, 0, 5, 0), b"hello");
        assert!(server.join().unwrap());
    }
}
