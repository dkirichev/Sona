//! The WebSocket sends what it is given at once: a call that goes over it has a small packet
//! every 20 ms, and TCP by itself would hold each back until the one before is confirmed.

use super::*;
use tokio::io::{copy_bidirectional, AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::MaybeTlsStream;

const KT: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

/// A server that takes one WebSocket and keeps it. Its port.
async fn server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (sock, _) = listener.accept().await.unwrap();
        let _kept = tokio_tungstenite::accept_async(sock).await.unwrap();
        std::future::pending::<()>().await;
    });
    port
}

/// A SOCKS5 proxy that takes one connection to 127.0.0.1:`port` through. Its URL.
async fn proxy_to(port: u16) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("socks5://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut head = [0u8; 2];
        sock.read_exact(&mut head).await.unwrap();
        let mut methods = vec![0u8; head[1] as usize];
        sock.read_exact(&mut methods).await.unwrap();
        sock.write_all(&[5, 0]).await.unwrap();
        // VER CMD RSV, an address by name: its length, itself, the port.
        let mut ask = [0u8; 5];
        sock.read_exact(&mut ask).await.unwrap();
        assert_eq!(ask[3], 3, "asked for by name");
        let mut name = vec![0u8; ask[4] as usize + 2];
        sock.read_exact(&mut name).await.unwrap();
        let mut there = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        sock.write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0])
            .await
            .unwrap();
        let _ = copy_bidirectional(&mut sock, &mut there).await;
    });
    url
}

async fn sends_at_once(host: &str, port: u16, proxy: Option<String>) -> bool {
    let ws = format!("ws://{host}:{port}/v1/ws");
    let c = Client::new(format!("http://{host}:{port}"), ws.clone(), KT).with_proxy(proxy);
    let ws = c.ws_connect(c.ws_request(&ws).unwrap()).await.unwrap();
    match ws.get_ref() {
        MaybeTlsStream::Plain(tcp) => tcp.nodelay().unwrap(),
        _ => panic!("no TLS here"),
    }
}

#[tokio::test]
async fn a_direct_connection_sends_at_once() {
    assert!(sends_at_once("127.0.0.1", server().await, None).await);
}

#[tokio::test]
async fn a_connection_through_a_proxy_sends_at_once() {
    let port = server().await;
    let proxy = proxy_to(port).await;
    assert!(sends_at_once("relay.example", port, Some(proxy)).await);
}
