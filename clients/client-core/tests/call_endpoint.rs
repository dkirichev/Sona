//! Where call media goes over QUIC is asked for once, not for every room — and again as soon as
//! what is known does not hold any more (`quicfind`).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use axum::extract::Request;
use axum::middleware::Next;
use axum::response::IntoResponse;
use client_core::call::CallWireEvent;
use client_core::Client;
use server::{app, AppState};

/// The relay before its restart: another certificate, on a port that still answers.
const BEFORE: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

/// A relay with a QUIC endpoint, that counts who asks for it in `asked` and names the certificate
/// [`BEFORE`] to the first `outdated` of them.
async fn relay(asked: Arc<AtomicUsize>, outdated: usize) -> Client {
    let state = AppState::default();
    let quic = server::quic::start(state.clone(), 0).expect("quic endpoint");
    *state.quic.lock().unwrap() = Some(quic);
    let router = app(state).layer(axum::middleware::from_fn(
        move |req: Request, next: Next| {
            let asked = asked.clone();
            async move {
                if req.uri().path() != "/v1/call/quic" {
                    return next.run(req).await;
                }
                let nth = asked.fetch_add(1, Ordering::SeqCst);
                let answer = next.run(req).await;
                if nth >= outdated {
                    return answer;
                }
                let body = axum::body::to_bytes(answer.into_body(), usize::MAX);
                let mut info: serde_json::Value =
                    serde_json::from_slice(&body.await.unwrap()).unwrap();
                info["cert_sha256"] = BEFORE.into();
                axum::Json(info).into_response()
            }
        },
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router.into_make_service())
            .await
            .unwrap();
    });
    let base = format!("http://{addr}");
    let pinned = Client::fetch_kt_pubkey(&base, None).await.unwrap();
    Client::new(&base, format!("ws://{addr}/v1/ws"), &pinned)
}

async fn transport(client: &Client) -> &'static str {
    let room = client_core::call::CallTicket::mint().call_id;
    client.join_call(&room).await.unwrap().transport()
}

#[tokio::test]
async fn rooms_joined_together_ask_once_and_later_ones_not_at_all() {
    let asked = Arc::new(AtomicUsize::new(0));
    let client = relay(asked.clone(), 0).await;
    let legs = tokio::join!(transport(&client), transport(&client), transport(&client));
    assert_eq!(legs, ("quic", "quic", "quic"));
    assert_eq!(transport(&client).await, "quic");
    assert_eq!(asked.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_relay_that_was_restarted_is_asked_again() {
    let asked = Arc::new(AtomicUsize::new(0));
    let client = relay(asked.clone(), 1).await;
    client.find_call_media().await;
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    assert_eq!(transport(&client).await, "quic");
    assert_eq!(transport(&client).await, "quic");
    assert_eq!(asked.load(Ordering::SeqCst), 2);
}

/// Before the next call it is asked for once more, and that call's rooms do not wait for it.
#[tokio::test]
async fn the_next_call_asks_again_and_waits_for_nothing() {
    let asked = Arc::new(AtomicUsize::new(0));
    let client = relay(asked.clone(), 0).await;
    client.find_call_media().await;
    client.find_call_media().await;
    assert_eq!(asked.load(Ordering::SeqCst), 1, "a moment later");
    tokio::time::sleep(std::time::Duration::from_millis(5200)).await;
    let legs = tokio::join!(client.find_call_media(), transport(&client));
    assert_eq!(legs.1, "quic");
    assert_eq!(asked.load(Ordering::SeqCst), 2);
}

/// A way to the relay's QUIC endpoint on which, once a connection is up, nothing of the relay's
/// comes back any more: what is sent to it still gets there. The port to go to.
async fn one_way(relay: std::net::SocketAddr) -> u16 {
    let front = Arc::new(tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let port = front.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut backs = std::collections::HashMap::new();
        let mut packet = [0u8; 2048];
        while let Ok((n, from)) = front.recv_from(&mut packet).await {
            if let std::collections::hash_map::Entry::Vacant(new) = backs.entry(from) {
                let back = Arc::new(tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap());
                back.connect(relay).await.unwrap();
                new.insert(back.clone());
                let front = front.clone();
                tokio::spawn(async move {
                    let mut packet = [0u8; 2048];
                    while let Ok(n) = back.recv(&mut packet).await {
                        // (The handshake's packets have a long header, all later ones a short.)
                        if packet[0] & 0x80 != 0 {
                            let _ = front.send_to(&packet[..n], from).await;
                        }
                    }
                });
            }
            let _ = backs[&from].send(&packet[..n]).await;
        }
    });
    port
}

/// The relay lets a member into the room over QUIC, and its word does not come back in time. The
/// member goes there over the WebSocket instead — and not beside itself: the seat it had is given
/// back, and is there for the other one of the call.
#[tokio::test]
async fn a_quic_join_that_is_given_up_gives_its_seat_back() {
    let state = AppState::default();
    let quic = server::quic::start(state.clone(), 0).expect("quic endpoint");
    let direct = std::net::SocketAddr::from(([127, 0, 0, 1], quic.port));
    let mut named = quic.clone();
    named.port = one_way(direct).await;
    *state.quic.lock().unwrap() = Some(named);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app(state).into_make_service())
            .await
            .unwrap();
    });
    let base = format!("http://{addr}");
    let pinned = Client::fetch_kt_pubkey(&base, None).await.unwrap();
    let client = Client::new(&base, format!("ws://{addr}/v1/ws"), &pinned);

    let room = client_core::call::CallTicket::mint().call_id;
    let mut first = client.join_call(&room).await.expect("the first is let in");
    assert_eq!(first.transport(), "ws");
    let joined = first.next_event().await.unwrap();
    let alone = |ev: &CallWireEvent| matches!(ev, CallWireEvent::Joined { peers: 1, .. });
    assert!(alone(&joined), "in the room beside itself: {joined:?}");
    let mut second = client.join_call_ws(&room).await.expect("so is the second");
    let joined = second.next_event().await.unwrap();
    assert!(matches!(joined, CallWireEvent::Joined { peers: 2, .. }));
    // Nor does the old seat end the room when it goes.
    let next = first.next_event().await.unwrap();
    assert!(matches!(next, CallWireEvent::PeerJoined), "{next:?}");
    let quiet = tokio::time::timeout(std::time::Duration::from_millis(500), first.next_event());
    assert!(quiet.await.is_err(), "the room ended");
}

/// The network lets nothing through to the endpoint. The first call finds that out and goes over
/// the WebSocket; the next one goes there at once.
#[tokio::test]
async fn a_network_that_lets_no_udp_through_costs_one_call_the_wait() {
    let state = AppState::default();
    let quic = server::quic::start(state.clone(), 0).expect("quic endpoint");
    // (Bound, and never read.)
    let nowhere = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut named = quic.clone();
    named.port = nowhere.local_addr().unwrap().port();
    *state.quic.lock().unwrap() = Some(named);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app(state).into_make_service())
            .await
            .unwrap();
    });
    let base = format!("http://{addr}");
    let pinned = Client::fetch_kt_pubkey(&base, None).await.unwrap();
    let client = Client::new(&base, format!("ws://{addr}/v1/ws"), &pinned);
    let first = std::time::Instant::now();
    let legs = tokio::join!(transport(&client), transport(&client));
    assert_eq!(legs, ("ws", "ws"));
    assert!(first.elapsed().as_secs() >= 2, "it was tried");
    for _ in 0..2 {
        let next = std::time::Instant::now();
        assert_eq!(transport(&client).await, "ws");
        assert!(next.elapsed().as_millis() < 1_000, "{:?}", next.elapsed());
    }
}
