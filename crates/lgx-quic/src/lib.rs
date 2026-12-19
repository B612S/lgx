//! QUIC transport for lgx.
//!
//! The whole application runs over QUIC: a bidirectional QUIC stream carries
//! the token-authenticated secure record layer (control, input, clipboard,
//! audio and pairing), and the control connection's application datagrams
//! carry HEVC video frames. There is no TCP and no raw-UDP fallback.
//!
//! QUIC's TLS layer uses a fresh ephemeral self-signed certificate and the
//! client does not pin it. Identity and message authentication come from the
//! existing token/code PSK handshake in `lgx_proto::secure`, which runs over
//! the QUIC stream; QUIC TLS provides confidentiality and the stream
//! multiplexing/reliability. This keeps pairing and client profiles unchanged.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use bytes::Bytes;
use lgx_proto::secure::Stream;
use quinn::crypto::rustls::QuicClientConfig;
use quinn::rustls::client::danger::{
    HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier,
};
use quinn::rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use quinn::rustls::{DigitallySignedStruct, Error as RustlsError, SignatureScheme};
use quinn::{ClientConfig, Connection, Endpoint, RecvStream, SendStream, ServerConfig, TransportConfig};

/// UDP socket buffers for video datagrams. A 1080p keyframe is a burst of
/// hundreds of datagrams; the default buffers drop the tail.
const DATAGRAM_BUFFER: usize = 8 << 20;

/// Initial QUIC handshake deadline. Without it a server that still speaks the
/// old TCP protocol (or a firewall dropping UDP) leaves the client waiting
/// indefinitely.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

#[allow(deprecated)] // ring has no post-quantum provider; keep the lightweight crypto stack
fn runtime() -> Arc<tokio::runtime::Runtime> {
    static RT: OnceLock<Arc<tokio::runtime::Runtime>> = OnceLock::new();
    RT.get_or_init(|| {
        // rustls 0.23 needs a process-wide crypto provider; lgx builds with
        // the ring provider only.
        let _ = quinn::rustls::crypto::ring::default_provider().install_default();
        Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .thread_name("lgx-quic")
                .build()
                .expect("lgx-quic runtime"),
        )
    })
    .clone()
}

fn transport_config() -> io::Result<TransportConfig> {
    let mut transport = TransportConfig::default();
    transport.datagram_receive_buffer_size(Some(DATAGRAM_BUFFER));
    transport.datagram_send_buffer_size(DATAGRAM_BUFFER);
    transport.keep_alive_interval(Some(Duration::from_secs(2)));
    let idle: quinn::IdleTimeout = Duration::from_secs(60)
        .try_into()
        .map_err(|_| io::Error::other("QUIC idle timeout out of range"))?;
    transport.max_idle_timeout(Some(idle));
    Ok(transport)
}

fn server_config() -> io::Result<ServerConfig> {
    let certified = rcgen::generate_simple_self_signed(vec!["lgx".to_string()])
        .map_err(|e| io::Error::other(format!("QUIC certificate: {e}")))?;
    let cert = CertificateDer::from(certified.cert);
    let key = PrivatePkcs8KeyDer::from(certified.signing_key.serialize_der());
    let mut config = ServerConfig::with_single_cert(vec![cert], key.into())
        .map_err(|e| io::Error::other(format!("QUIC server certificate: {e}")))?;
    let transport = Arc::get_mut(&mut config.transport)
        .ok_or_else(|| io::Error::other("QUIC transport config is shared"))?;
    *transport = transport_config()?;
    Ok(config)
}

#[allow(deprecated)] // ring provider; see runtime()
fn client_config() -> io::Result<ClientConfig> {
    let crypto = quinn::rustls::ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(SkipServerVerification::new())
        .with_no_client_auth();
    let quic = QuicClientConfig::try_from(crypto)
        .map_err(|e| io::Error::other(format!("QUIC client config: {e}")))?;
    let mut config = ClientConfig::new(Arc::new(quic));
    config.transport_config(Arc::new(transport_config()?));
    Ok(config)
}

/// Accepts any server certificate. QUIC TLS is not the identity layer: the
/// token/code PSK handshake inside the stream authenticates both ends.
#[derive(Debug)]
struct SkipServerVerification(Arc<quinn::rustls::crypto::CryptoProvider>);

impl SkipServerVerification {
    #[allow(deprecated)] // ring provider; see runtime()
    fn new() -> Arc<Self> {
        Arc::new(Self(Arc::new(
            quinn::rustls::crypto::ring::default_provider(),
        )))
    }
}

impl ServerCertVerifier for SkipServerVerification {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, RustlsError> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        quinn::rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        quinn::rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0
            .signature_verification_algorithms
            .supported_schemes()
    }
}

fn resolve(addr: &str) -> io::Result<SocketAddr> {
    addr.to_socket_addrs()?
        .next()
        .ok_or_else(|| io::Error::other(format!("no address for {addr}")))
}

/// A QUIC listening endpoint. Each connection carries one control stream.
pub struct Server {
    endpoint: Arc<Endpoint>,
    runtime: Arc<tokio::runtime::Runtime>,
    local: SocketAddr,
}

impl Server {
    /// Bind a QUIC server on `addr` (UDP).
    pub fn bind(addr: &str) -> io::Result<Self> {
        let runtime = runtime();
        let local = resolve(addr)?;
        let endpoint = {
            let _enter = runtime.enter();
            Endpoint::server(server_config()?, local)?
        };
        let local = endpoint.local_addr()?;
        Ok(Self {
            endpoint: Arc::new(endpoint),
            runtime,
            local,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local
    }

    /// Block until the next QUIC client connects.
    pub fn accept(&self) -> io::Result<Session> {
        let endpoint = Arc::clone(&self.endpoint);
        let runtime = Arc::clone(&self.runtime);
        let connection = runtime.block_on(async move {
            let incoming = endpoint
                .accept()
                .await
                .ok_or_else(|| io::Error::other("QUIC endpoint closed"))?;
            incoming.await.map_err(io::Error::other)
        })?;
        Ok(self.session(connection))
    }

    /// Accept with a deadline; used by the one-shot pairing listener.
    pub fn accept_timeout(&self, timeout: Duration) -> io::Result<Option<Session>> {
        let endpoint = Arc::clone(&self.endpoint);
        let runtime = Arc::clone(&self.runtime);
        let result = runtime.block_on(async move {
            tokio::time::timeout(timeout, async move {
                let incoming = endpoint
                    .accept()
                    .await
                    .ok_or_else(|| io::Error::other("QUIC endpoint closed"))?;
                incoming.await.map_err(io::Error::other)
            })
            .await
        });
        match result {
            Ok(Ok(connection)) => Ok(Some(self.session(connection))),
            Ok(Err(e)) => Err(e),
            Err(_) => Ok(None),
        }
    }

    fn session(&self, connection: Connection) -> Session {
        Session {
            connection,
            endpoint: Arc::clone(&self.endpoint),
            runtime: Arc::clone(&self.runtime),
        }
    }
}

/// A connected QUIC session. Cloning the handle is cheap and keeps the
/// endpoint alive.
#[derive(Clone)]
pub struct Session {
    connection: Connection,
    #[allow(dead_code)]
    endpoint: Arc<Endpoint>,
    runtime: Arc<tokio::runtime::Runtime>,
}

impl Session {
    /// Connect to a QUIC server. This blocks until the handshake completes.
    pub fn connect(addr: &str) -> io::Result<Self> {
        let runtime = runtime();
        let addresses: Vec<SocketAddr> = addr.to_socket_addrs()?.collect();
        if addresses.is_empty() {
            return Err(io::Error::other(format!("no address for {addr}")));
        }
        let mut last_err = None;
        for target in addresses {
            let bind = if target.is_ipv6() {
                SocketAddr::from(([0u16; 8], 0))
            } else {
                SocketAddr::from(([0u8; 4], 0))
            };
            let mut endpoint = {
                let _enter = runtime.enter();
                match Endpoint::client(bind) {
                    Ok(e) => e,
                    Err(e) => {
                        last_err = Some(io::Error::other(e));
                        continue;
                    }
                }
            };
            endpoint.set_default_client_config(client_config()?);
            let connection = runtime.block_on(async {
                let connecting = endpoint.connect(target, "lgx").map_err(io::Error::other)?;
                match tokio::time::timeout(CONNECT_TIMEOUT, connecting).await {
                    Ok(result) => result.map_err(io::Error::other),
                    Err(_) => Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!(
                            "QUIC handshake with {target} timed out: the server may still be the old TCP build, or UDP is blocked"
                        ),
                    )),
                }
            });
            match connection {
                Ok(connection) => {
                    return Ok(Self {
                        connection,
                        endpoint: Arc::new(endpoint),
                        runtime,
                    })
                }
                Err(e) => last_err = Some(e),
            }
        }
        Err(last_err.unwrap_or_else(|| io::Error::other("QUIC connect failed")))
    }

    pub fn remote_address(&self) -> SocketAddr {
        self.connection.remote_address()
    }

    /// Server side: accept the bidirectional stream the client opens.
    pub fn accept_stream(&self) -> io::Result<QuicStream> {
        let (send, recv) = self
            .runtime
            .block_on(self.connection.accept_bi())
            .map_err(io::Error::other)?;
        Ok(QuicStream::new(
            Arc::clone(&self.runtime),
            self.connection.clone(),
            send,
            recv,
        ))
    }

    /// Client side: open the bidirectional stream carrying the secure layer.
    pub fn open_stream(&self) -> io::Result<QuicStream> {
        let (send, recv) = self
            .runtime
            .block_on(self.connection.open_bi())
            .map_err(io::Error::other)?;
        Ok(QuicStream::new(
            Arc::clone(&self.runtime),
            self.connection.clone(),
            send,
            recv,
        ))
    }

    /// Send one unreliable QUIC application datagram.
    pub fn send_datagram(&self, data: &[u8]) -> io::Result<()> {
        self.connection
            .send_datagram(Bytes::copy_from_slice(data))
            .map_err(|e| match e {
                quinn::SendDatagramError::TooLarge => io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "QUIC datagram exceeds the current path/peer limit",
                ),
                quinn::SendDatagramError::UnsupportedByPeer | quinn::SendDatagramError::Disabled => {
                    io::Error::new(io::ErrorKind::Unsupported, "QUIC datagrams are not enabled")
                }
                other => io::Error::other(other),
            })
    }

    /// Receive one datagram, returning `None` on timeout.
    pub fn recv_datagram_timeout(&self, timeout: Duration) -> io::Result<Option<Vec<u8>>> {
        let connection = &self.connection;
        match self.runtime.block_on(async {
            tokio::time::timeout(timeout, connection.read_datagram()).await
        }) {
            Ok(Ok(bytes)) => Ok(Some(bytes.to_vec())),
            Ok(Err(e)) => Err(io::Error::other(e)),
            Err(_) => Ok(None),
        }
    }

    pub fn max_datagram_size(&self) -> Option<usize> {
        self.connection.max_datagram_size()
    }

    pub fn close(&self) {
        self.connection.close(0u32.into(), b"closed");
    }
}

/// A blocking QUIC bidirectional stream. One reader and one writer thread may
/// use clones concurrently; each direction is serialized by its own mutex.
#[derive(Clone)]
pub struct QuicStream {
    runtime: Arc<tokio::runtime::Runtime>,
    connection: Connection,
    send: Arc<Mutex<SendStream>>,
    recv: Arc<Mutex<RecvStream>>,
    read_timeout: Arc<Mutex<Option<Duration>>>,
    write_timeout: Arc<Mutex<Option<Duration>>>,
}

enum ReadOutcome {
    Done(Result<Option<usize>, quinn::ReadError>),
    TimedOut,
}

enum WriteOutcome {
    Done(Result<usize, quinn::WriteError>),
    TimedOut,
}

impl QuicStream {
    fn new(
        runtime: Arc<tokio::runtime::Runtime>,
        connection: Connection,
        send: SendStream,
        recv: RecvStream,
    ) -> Self {
        Self {
            runtime,
            connection,
            send: Arc::new(Mutex::new(send)),
            recv: Arc::new(Mutex::new(recv)),
            read_timeout: Arc::new(Mutex::new(None)),
            write_timeout: Arc::new(Mutex::new(None)),
        }
    }
}

impl Read for QuicStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut recv = self
            .recv
            .lock()
            .map_err(|_| io::Error::other("QUIC recv lock"))?;
        let timeout = *self
            .read_timeout
            .lock()
            .map_err(|_| io::Error::other("QUIC timeout lock"))?;
        let future = recv.read(buf);
        let outcome = if let Some(timeout) = timeout {
            self.runtime.block_on(async {
                match tokio::time::timeout(timeout, future).await {
                    Ok(result) => ReadOutcome::Done(result),
                    Err(_) => ReadOutcome::TimedOut,
                }
            })
        } else {
            ReadOutcome::Done(self.runtime.block_on(future))
        };
        match outcome {
            ReadOutcome::TimedOut => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "QUIC read timeout",
            )),
            ReadOutcome::Done(Ok(Some(n))) => Ok(n),
            ReadOutcome::Done(Ok(None)) => Ok(0),
            ReadOutcome::Done(Err(e)) => Err(io::Error::other(e)),
        }
    }
}

impl Write for QuicStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut send = self
            .send
            .lock()
            .map_err(|_| io::Error::other("QUIC send lock"))?;
        let timeout = *self
            .write_timeout
            .lock()
            .map_err(|_| io::Error::other("QUIC timeout lock"))?;
        let future = send.write(buf);
        let outcome = if let Some(timeout) = timeout {
            self.runtime.block_on(async {
                match tokio::time::timeout(timeout, future).await {
                    Ok(result) => WriteOutcome::Done(result),
                    Err(_) => WriteOutcome::TimedOut,
                }
            })
        } else {
            WriteOutcome::Done(self.runtime.block_on(future))
        };
        match outcome {
            WriteOutcome::TimedOut => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "QUIC write timeout",
            )),
            WriteOutcome::Done(result) => result.map_err(io::Error::other),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Stream for QuicStream {
    fn try_clone_stream(&self) -> io::Result<Box<dyn Stream>> {
        Ok(Box::new(self.clone()))
    }

    fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        *self
            .read_timeout
            .lock()
            .map_err(|_| io::Error::other("QUIC timeout lock"))? = timeout;
        Ok(())
    }

    fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        *self
            .write_timeout
            .lock()
            .map_err(|_| io::Error::other("QUIC timeout lock"))? = timeout;
        Ok(())
    }

    fn shutdown_stream(&self) {
        self.connection.close(0u32.into(), b"closed");
    }
}
