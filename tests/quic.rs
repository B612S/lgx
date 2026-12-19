//! QUIC transport tests: real loopback connections carrying the secure layer
//! over a QUIC stream and video payloads as QUIC datagrams.

use std::thread;
use std::time::Duration;

use lgx_proto::{msg, secure, Msg};

const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[test]
fn quic_stream_carries_the_secure_layer_and_datagrams() {
    let server = lgx_quic::Server::bind("127.0.0.1:0").unwrap();
    let addr = server.local_addr().to_string();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let server_thread = thread::spawn(move || {
        let session = server.accept().unwrap();
        let mut stream = session.accept_stream().unwrap();
        let id = secure::server_read_id(&mut stream).unwrap();
        assert_eq!(id, "archlinux");
        let secure = secure::server_handshake(Box::new(stream), TOKEN).unwrap();
        let (auth, token) = secure.recv_msg().unwrap();
        assert_eq!((auth.typ, token.as_slice()), (msg::AUTH, TOKEN.as_bytes()));
        secure
            .send_msg(Msg::new(msg::HELLO, 1, 1920, 1080), &[])
            .unwrap();
        session.send_datagram(b"video-over-quic").unwrap();
        // Keep the connection alive until the client has read the datagram.
        let _ = done_rx.recv_timeout(Duration::from_secs(2));
    });

    let session = lgx_quic::Session::connect(&addr).unwrap();
    let stream = session.open_stream().unwrap();
    let secure = secure::client_handshake_id(Box::new(stream), "archlinux", TOKEN).unwrap();
    secure
        .send_msg(Msg::new(msg::AUTH, 0, TOKEN.len() as i32, 0), TOKEN.as_bytes())
        .unwrap();
    let (hello, _) = secure.recv_msg().unwrap();
    assert_eq!((hello.typ, hello.code, hello.a, hello.b), (msg::HELLO, 1, 1920, 1080));
    let dg = session
        .recv_datagram_timeout(Duration::from_secs(2))
        .unwrap()
        .expect("a video datagram");
    assert_eq!(dg, b"video-over-quic");
    let _ = done_tx.send(());
    server_thread.join().unwrap();
}
