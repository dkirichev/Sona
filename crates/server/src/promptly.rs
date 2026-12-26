//! Connections that send at once what they are given to send.
//!
//! TCP by itself holds a small packet back for as long as the one before it is not confirmed, to
//! put more into it. Nearly everything the relay sends on a socket is small and wanted now: a
//! typing sign, a ring, and above all the 50 frames a second of a call that goes over the
//! WebSocket, which came in twos and threes that way.

use axum::serve::{Listener, ListenerExt};
use tokio::net::{TcpListener, TcpStream};

/// `listener`, with every connection it accepts set to send promptly.
pub fn promptly(
    listener: TcpListener,
) -> impl Listener<Io = TcpStream, Addr = std::net::SocketAddr> {
    listener.tap_io(|connection| {
        // (Fails only for a connection that is gone already.)
        let _ = connection.set_nodelay(true);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_connection_sends_at_once() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _client = TcpStream::connect(addr).await.unwrap();
        let (connection, _) = promptly(listener).accept().await;
        assert!(connection.nodelay().unwrap());
    }
}
