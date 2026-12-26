//! One id, two ciphertexts, through the real server and its database: both are handed over, in
//! the order they came, each until it is acknowledged, and a restart changes nothing about it.
//! And what goes from a mailbox goes from the disk as well.

use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use crypto_core::ratchet::RatchetEngine;
use futures_util::{SinkExt, StreamExt};
use kt_log::{KtEntry, KtLog};
use protocol_types::{Envelope, IdentityHash, PayloadKind};
use rand::RngCore;
use serde_json::{json, Value};
use server::store::MAX_UNCLAIMED;
use server::{app, AppState, Config, Db};
use tokio_tungstenite::tungstenite::Message as Ws;
use tower::ServiceExt;

const KEY: [u8; 32] = [4u8; 32];

/// A database that is gone with the test, and the key of a log to start on it.
struct Disk(String, String);

impl Disk {
    fn new() -> Self {
        let mut n = [0u8; 8];
        rand::rngs::OsRng.fill_bytes(&mut n);
        let path = std::env::temp_dir().join(format!("sc-same-id-{}.sqlite", hex::encode(n)));
        let seed = KtLog::generate().signing_key_seed_b64();
        Self(path.to_string_lossy().into_owned(), seed)
    }

    fn start(&self) -> AppState {
        let db = Db::open(&self.0, &KEY).unwrap();
        let kt = KtLog::from_seed_b64(&self.1).unwrap();
        AppState::persistent(Config::default(), kt, db.with_queue_sync_normal(true))
    }

    /// End the relay, as its process would: once nothing of it runs any more (the task of a
    /// socket that was closed a moment ago does), with everything it had to write written. The
    /// rows it leaves in the queue's table.
    async fn end(&self, state: AppState) -> i64 {
        for _ in 0..1000 {
            if std::sync::Arc::strong_count(&state.inner) == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(std::sync::Arc::strong_count(&state.inner), 1);
        drop(state);
        let conn = rusqlite::Connection::open(&self.0).unwrap();
        conn.query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0))
            .unwrap()
    }
}

impl Drop for Disk {
    fn drop(&mut self) {
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", self.0));
        }
    }
}

async fn call(state: &AppState, req: Request<Body>) -> (StatusCode, Value) {
    let resp = app(state.clone()).oneshot(req).await.unwrap();
    let status = resp.status();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await;
    let body = serde_json::from_slice(&body.unwrap()).unwrap_or(Value::Null);
    (status, body)
}

async fn post(state: &AppState, uri: &str, body: String) -> StatusCode {
    let req = Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(body));
    call(state, req.unwrap()).await.0
}

async fn register(state: &AppState, name: &str) -> RatchetEngine {
    let mut engine = RatchetEngine::new();
    let hash = IdentityHash::from_identifier(name).as_str().to_string();
    let (identity, signing) = (engine.identity_key(), engine.signing_key());
    let entry = KtEntry::new_claim(hash, identity, signing, 100, |p| engine.sign(p));
    let body = json!({ "entry": entry, "one_time_keys": engine.generate_one_time_keys(2) });
    let status = post(state, "/v1/register", body.to_string()).await;
    assert_eq!(status, StatusCode::OK);
    engine
}

fn envelope(to: &str, id: &str, ciphertext: &str) -> String {
    let env = Envelope {
        to: IdentityHash::from_identifier(to),
        ciphertext: ciphertext.into(),
        kind: PayloadKind::Message,
        msg_id: id.into(),
        expires_at: None,
        wake: Default::default(),
        raw_identifier: None,
    };
    serde_json::to_string(&env).unwrap()
}

/// Connect `name`'s delivery socket, read what waits up to `ready`, acknowledge the first
/// `acks` of it by its id, and close: the ciphertexts, in order.
async fn read(state: &AppState, name: &str, engine: &RatchetEngine, acks: usize) -> Vec<String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let service = app(state.clone()).into_make_service();
    let server = tokio::spawn(async move { axum::serve(listener, service).await });
    let hash = IdentityHash::from_identifier(name).as_str().to_string();
    let ask = Request::builder().uri(format!("/v1/challenge?hash={hash}"));
    let (_, challenge) = call(state, ask.body(Body::empty()).unwrap()).await;
    let nonce = challenge["nonce"].as_str().unwrap();
    let signature = engine.sign(&protocol_types::ws_auth_signing_message(&hash, nonce));
    let url = format!("ws://{addr}/v1/ws");
    let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    let auth = json!({ "type": "auth", "hash": hash, "nonce": nonce, "signature": signature });
    ws.send(Ws::Text(auth.to_string())).await.unwrap();
    let mut got = Vec::new();
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(10), ws.next()).await;
        let Ws::Text(text) = frame.unwrap().unwrap().unwrap() else {
            continue;
        };
        let frame: Value = serde_json::from_str(&text).unwrap();
        if frame["type"] == "ready" {
            break;
        }
        got.push(frame["envelope"].clone());
    }
    for env in &got[..acks] {
        let ack = json!({ "type": "ack", "msg_id": env["msg_id"] });
        ws.send(Ws::Text(ack.to_string())).await.unwrap();
    }
    // Read by the relay once the socket is seen closed by it.
    ws.close(None).await.unwrap();
    while let Some(Ok(_)) = ws.next().await {}
    let to = IdentityHash::from_hex(&hash).unwrap();
    for _ in 0..500 {
        if state.inner.lock().unwrap().store.depth(&to) == got.len() - acks {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    server.abort();
    let texts = got.iter().map(|env| env["ciphertext"].as_str().unwrap());
    texts.map(str::to_owned).collect()
}

#[tokio::test]
async fn both_ciphertexts_of_an_id_are_handed_over_and_kept_until_acknowledged() {
    let disk = Disk::new();
    let bob;
    {
        let state = disk.start();
        bob = register(&state, "bob").await;
        for (id, text) in [("m", "one"), ("x", "between"), ("m", "two"), ("m", "one")] {
            let status = post(&state, "/v1/messages", envelope("bob", id, text)).await;
            assert_eq!(status, StatusCode::ACCEPTED);
        }
        assert_eq!(
            read(&state, "bob", &bob, 0).await,
            ["one", "between", "two"]
        );
        assert_eq!(disk.end(state).await, 3);
    }
    {
        let state = disk.start();
        // The first copy is acknowledged, and its row goes: not the other one's.
        assert_eq!(
            read(&state, "bob", &bob, 2).await,
            ["one", "between", "two"]
        );
        assert_eq!(disk.end(state).await, 1);
    }
    {
        let state = disk.start();
        let again = post(&state, "/v1/messages", envelope("bob", "m", "two")).await;
        assert_eq!(again, StatusCode::ACCEPTED);
        assert_eq!(read(&state, "bob", &bob, 1).await, ["two"]);
        let again = post(&state, "/v1/messages", envelope("bob", "m", "two")).await;
        assert_eq!(again, StatusCode::ACCEPTED);
        assert!(read(&state, "bob", &bob, 0).await.is_empty(), "taken");
        assert_eq!(disk.end(state).await, 0);
    }
}

#[tokio::test]
async fn what_goes_from_a_mailbox_goes_from_the_disk_too() {
    let disk = Disk::new();
    let nobody = |i: usize| IdentityHash::from_identifier(&format!("nobody{i}"));
    let there = |state: &AppState, i: usize| {
        let inner = state.inner.lock().unwrap();
        inner.store.depth(&nobody(i)) == 1
    };
    let (bob, first) = {
        let state = disk.start();
        let bob = register(&state, "bob").await;
        let status = post(&state, "/v1/messages", envelope("bob", "m", "for bob")).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        for i in 0..=MAX_UNCLAIMED {
            // (Each from an address of its own, as it were: this is not about their limits.)
            state.inner.lock().unwrap().msg_rate = server::auth::RateLimiter::new(1, 1);
            let env = envelope(&format!("nobody{i}"), "m", "for nobody");
            let status = post(&state, "/v1/messages", env).await;
            assert_eq!(status, StatusCode::ACCEPTED, "{i}");
        }
        let first = (0..=MAX_UNCLAIMED).find(|i| there(&state, *i)).unwrap();
        assert!((1..MAX_UNCLAIMED / 2).contains(&first));
        let rows = disk.end(state).await;
        assert_eq!(rows as usize, MAX_UNCLAIMED + 1 - first + 1);
        (bob, first)
    };
    let state = disk.start();
    for i in 0..=MAX_UNCLAIMED {
        assert_eq!(there(&state, i), i >= first, "{i}");
    }
    assert_eq!(read(&state, "bob", &bob, 1).await, ["for bob"]);
    let carol = register(&state, "carol").await;
    let status = post(&state, "/v1/messages", envelope("carol", "m", "for carol")).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(read(&state, "carol", &carol, 1).await, ["for carol"]);
}
