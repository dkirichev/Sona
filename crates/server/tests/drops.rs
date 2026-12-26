//! What the relay counts as dropped (`server::droplog`), where it happens in the real server:
//! a delivery socket that does not read, one too many for an address, and a full mailbox.

use std::net::SocketAddr;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use crypto_core::ratchet::RatchetEngine;
use futures_util::{SinkExt, StreamExt};
use kt_log::KtEntry;
use protocol_types::{Envelope, IdentityHash, PayloadKind};
use serde_json::{json, Value};
use server::droplog::What;
use server::{app, AppState, Config};
use tokio_tungstenite::tungstenite::Message as Ws;
use tower::ServiceExt;

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// A relay that has just said something: what it drops now is counted and not said yet.
async fn relay(config: Config) -> (AppState, SocketAddr) {
    let state = AppState::new(config);
    let said = What {
        full: 1,
        ..What::default()
    };
    let now = server::state::now();
    state.inner.lock().unwrap().dropped.note(said, now);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let service = app(state.clone()).into_make_service();
    tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
    (state, addr)
}

/// Until the relay has counted something.
async fn counted(state: &AppState) -> What {
    for _ in 0..600 {
        let what = state.inner.lock().unwrap().dropped.unsaid();
        if what != What::default() {
            return what;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("nothing was counted");
}

/// `name` registers, and opens a delivery socket: it was told `ready`.
async fn socket(state: &AppState, addr: SocketAddr, name: &str) -> (Socket, String) {
    let mut engine = RatchetEngine::new();
    let hash = IdentityHash::from_identifier(name).as_str().to_string();
    let entry = KtEntry::new_claim(
        hash.clone(),
        engine.identity_key(),
        engine.signing_key(),
        100,
        |p| engine.sign(p),
    );
    let body = json!({ "entry": entry, "one_time_keys": engine.generate_one_time_keys(1) });
    let register = Request::post("/v1/register")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()));
    let answer = app(state.clone()).oneshot(register.unwrap()).await.unwrap();
    assert_eq!(answer.status(), StatusCode::OK);
    let ask = Request::get(format!("/v1/challenge?hash={hash}"));
    let answer = app(state.clone()).oneshot(ask.body(Body::empty()).unwrap());
    let body = axum::body::to_bytes(answer.await.unwrap().into_body(), usize::MAX).await;
    let challenge: Value = serde_json::from_slice(&body.unwrap()).unwrap();
    let nonce = challenge["nonce"].as_str().unwrap();
    let signature = engine.sign(&protocol_types::ws_auth_signing_message(&hash, nonce));
    let url = format!("ws://{addr}/v1/ws");
    let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    let auth = json!({ "type": "auth", "hash": hash, "nonce": nonce, "signature": signature });
    ws.send(Ws::Text(auth.to_string())).await.unwrap();
    let ready = ws.next().await.unwrap().unwrap().into_text().unwrap();
    assert!(ready.contains("ready"), "{ready}");
    (ws, hash)
}

#[tokio::test]
async fn a_socket_that_does_not_read_is_counted_and_one_that_leaves_is_not() {
    let (state, addr) = relay(Config::default()).await;
    let (mut leaves, _) = socket(&state, addr, "ann").await;
    leaves.close(None).await.unwrap();
    while let Some(Ok(_)) = leaves.next().await {}
    let (_does_not_read, hash) = socket(&state, addr, "bob").await;
    let there = |state: &AppState| state.inner.lock().unwrap().live.get(&hash).cloned();
    let frame = "x".repeat(1 << 20);
    for sender in there(&state).unwrap() {
        for _ in 0..64 {
            let _ = sender.send(frame.clone());
        }
    }
    let behind = What {
        behind: 1,
        ..What::default()
    };
    assert_eq!(counted(&state).await, behind);
    assert!(there(&state).is_none(), "and it is let go of");
}

#[tokio::test]
async fn a_socket_too_many_and_a_full_mailbox_are_counted() {
    let config = Config {
        max_ws_per_client: 1,
        ..Config::default()
    };
    let (state, addr) = relay(config).await;
    let (_open, _) = socket(&state, addr, "bob").await;
    let url = format!("ws://{addr}/v1/ws");
    let (_too_many, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    let refused = What {
        refused: 1,
        ..What::default()
    };
    assert_eq!(counted(&state).await, refused);

    let posts = server::store::MAX_MAILBOX_DEPTH + 3;
    for i in 0..posts {
        let env = Envelope {
            to: IdentityHash::from_identifier("bob"),
            ciphertext: "x".into(),
            kind: PayloadKind::Message,
            msg_id: format!("m{i}"),
            expires_at: None,
            wake: Default::default(),
            raw_identifier: None,
        };
        let post = Request::post("/v1/messages")
            .header("content-type", "application/json")
            .header("x-real-ip", format!("10.0.{}.1", i / 50))
            .body(Body::from(serde_json::to_string(&env).unwrap()));
        let answer = app(state.clone()).oneshot(post.unwrap()).await.unwrap();
        assert_eq!(answer.status(), StatusCode::ACCEPTED);
    }
    let both = What { full: 3, ..refused };
    assert_eq!(state.inner.lock().unwrap().dropped.unsaid(), both);
}
