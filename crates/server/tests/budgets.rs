//! The per-address budgets of the chat surface: `/v1/messages` and the KT reads.
//!
//! Sized from what honest multi-device chatting costs (two people with a phone and a
//! desktop each, behind one home address, a message every two seconds each), while a
//! flood is still refused — and every refusal says when to come back (`Retry-After`).

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use crypto_core::ratchet::RatchetEngine;
use kt_log::KtEntry;
use protocol_types::{Envelope, IdentityHash, PayloadKind};
use serde_json::{json, Value};
use server::room::{LARGE_BYTES_PER_MINUTE, LARGE_BYTES_UNDER_PRESSURE};
use server::state::{KT_READS_PER_MINUTE, MESSAGES_PER_MINUTE, MESSAGE_BYTES_PER_MINUTE};
use server::{app, AppState};
use tower::ServiceExt;

/// Status and `Retry-After` (seconds) of one request.
async fn send(state: &AppState, req: Request<Body>) -> (StatusCode, Option<u64>) {
    let resp = app(state.clone()).oneshot(req).await.unwrap();
    let retry_after = resp
        .headers()
        .get(header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok());
    (resp.status(), retry_after)
}

async fn post_envelope(
    state: &AppState,
    to: &str,
    msg_id: &str,
    size: usize,
) -> (StatusCode, Option<u64>) {
    post_from(state, "one", to, msg_id, size).await
}

async fn post_from(
    state: &AppState,
    ip: &str,
    to: &str,
    msg_id: &str,
    size: usize,
) -> (StatusCode, Option<u64>) {
    let env = Envelope {
        to: IdentityHash::from_hex(to).unwrap(),
        ciphertext: "x".repeat(size),
        kind: PayloadKind::Message,
        msg_id: msg_id.to_string(),
        expires_at: None,
        wake: Default::default(),
        raw_identifier: None,
    };
    let req = Request::builder()
        .method("POST")
        .uri("/v1/messages")
        .header("content-type", "application/json")
        .header("x-real-ip", ip)
        .body(Body::from(serde_json::to_string(&env).unwrap()))
        .unwrap();
    send(state, req).await
}

async fn get(state: &AppState, uri: &str) -> (StatusCode, Option<u64>) {
    let req = Request::builder()
        .method("GET")
        .uri(uri)
        .body(Body::empty())
        .unwrap();
    send(state, req).await
}

async fn register(state: &AppState, account_id: &str) -> String {
    let engine = RatchetEngine::new();
    let hash = IdentityHash::from_identifier(account_id)
        .as_str()
        .to_string();
    let entry = KtEntry::new_claim(
        hash.clone(),
        engine.identity_key(),
        engine.signing_key(),
        100,
        |p| engine.sign(p),
    );
    let body: Value = json!({ "entry": entry, "one_time_keys": [] });
    let req = Request::builder()
        .method("POST")
        .uri("/v1/register")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    assert_eq!(send(state, req).await.0, StatusCode::OK);
    hash
}

fn mailbox(name: &str) -> String {
    IdentityHash::from_identifier(name).as_str().to_string()
}

/// Two people chatting fast behind one address, both with a phone and a desktop: about
/// 720 envelopes a minute in a 1:1 chat (messages, self-sync copies, typing, delivery and
/// read receipts), about 1500 in a group of five; and their KT reads — 0.1.72 clients read
/// the log's head once per message (30 a minute each) and resolve an account again only
/// when the log moved: 240 covers both chatters with every member of a group of five
/// resolved afresh several times a minute, opening chats, the transfer poll and the audit.
/// Not one of them may be refused.
#[tokio::test]
async fn two_fast_multi_device_chatters_behind_one_address_are_never_refused() {
    let state = AppState::default();
    let ana = register(&state, "budget-ana").await;
    let ben = register(&state, "budget-ben").await;
    let boxes = [
        mailbox("budget-ana"),
        mailbox("budget-ben"),
        mailbox("ana-d2"),
        mailbox("ben-d2"),
    ];
    for i in 0..1500 {
        // A sealed text, typing signal or receipt is ~700 bytes of ciphertext; 2 KiB is generous.
        let (status, _) = post_envelope(&state, &boxes[i % 4], &format!("m{i}"), 2048).await;
        assert_eq!(status, StatusCode::ACCEPTED, "envelope {i}");
    }
    for i in 0..120 {
        for hash in [&ana, &ben] {
            let (status, _) = get(&state, &format!("/v1/kt/proof/{hash}")).await;
            assert_eq!(status, StatusCode::OK, "KT read {i}");
        }
    }
}

/// One 0.1.71 device in a fast 1:1 chat re-reads both accounts for every message and read
/// receipt it sends: about 240 KT reads a minute. The budget still covers it.
#[tokio::test]
async fn one_older_client_chatting_fast_is_never_refused_its_kt_reads() {
    let state = AppState::default();
    let ana = register(&state, "budget-old-ana").await;
    let ben = register(&state, "budget-old-ben").await;
    for i in 0..60 {
        for hash in [&ana, &ben] {
            for read in ["proof", "roster"] {
                let (status, _) = get(&state, &format!("/v1/kt/{read}/{hash}")).await;
                assert_ne!(status, StatusCode::TOO_MANY_REQUESTS, "KT read {i}");
            }
        }
    }
}

/// A flood is still refused once the count is spent, and told when the window opens.
#[tokio::test]
async fn an_envelope_flood_is_refused_with_retry_after() {
    let state = AppState::default();
    let to = mailbox("budget-flood");
    for i in 0..MESSAGES_PER_MINUTE {
        let (status, _) = post_envelope(&state, &to, &format!("f{i}"), 16).await;
        assert_eq!(
            status,
            StatusCode::ACCEPTED,
            "envelope {i} is inside the budget"
        );
    }
    let (status, retry_after) = post_envelope(&state, &to, "over", 16).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    let wait = retry_after.expect("a refusal carries Retry-After");
    assert!(
        (1..=60).contains(&wait),
        "Retry-After {wait} is within the window"
    );
}

/// Post envelopes of `size` from one address until one is refused: how many were taken, and
/// when to come back.
async fn until_refused(
    state: &AppState,
    ip: &str,
    size: usize,
    to: impl Fn(usize) -> String,
) -> (u64, u64) {
    for i in 0..10_000 {
        match post_from(state, ip, &to(i), &format!("{ip}-{size}-{i}"), size).await {
            (StatusCode::ACCEPTED, _) => {}
            (StatusCode::TOO_MANY_REQUESTS, retry_after) => {
                return (
                    i as u64,
                    retry_after.expect("a refusal carries Retry-After"),
                );
            }
            (other, _) => panic!("unexpected {other}"),
        }
    }
    panic!("never refused");
}

/// What an address posts of large envelopes is bounded in bytes, over all mailboxes and — at
/// what it could always put into one — for a single one; and none of it is refused to its
/// texts, or to somebody else.
#[tokio::test]
async fn large_envelopes_have_a_bounded_measure_of_their_own() {
    let state = AppState::default();
    let big = 60 * 1024;
    let cost = big as u64 + 300;
    let (taken, wait) =
        until_refused(&state, "a", big, |i| mailbox(&format!("budget-big-{i}"))).await;
    assert!((1..=60).contains(&wait));
    assert!(taken * big as u64 <= LARGE_BYTES_PER_MINUTE);
    assert!((taken + 1) * cost > LARGE_BYTES_PER_MINUTE, "{taken}");
    for i in 0..500 {
        let to = mailbox(&format!("budget-text-{i}"));
        let (status, _) = post_from(&state, "a", &to, &format!("t{i}"), 700).await;
        assert_eq!(status, StatusCode::ACCEPTED, "a text beside them");
    }

    let one = mailbox("budget-one");
    let (taken, wait) = until_refused(&state, "b", big, |_| one.clone()).await;
    assert!((1..=60).contains(&wait));
    assert!(taken * big as u64 <= MESSAGE_BYTES_PER_MINUTE);
    assert!(taken >= 55, "about the old 60 a minute, got {taken}");
    let elsewhere = post_from(&state, "b", &mailbox("budget-two"), "two", big).await;
    assert_eq!(elsewhere.0, StatusCode::ACCEPTED);
    let another = post_from(&state, "c", &one, "three", big).await;
    assert_eq!(another.0, StatusCode::ACCEPTED);
}

/// A row of stickers as people send them: ten to a group of ten with two devices each, and the
/// chatting that goes on beside it, from one address. Nothing is refused.
#[tokio::test]
async fn ten_stickers_to_a_large_group_and_the_texts_beside_them_all_get_in() {
    let state = AppState::default();
    for sticker in 0..10 {
        for device in 0..19 {
            let to = mailbox(&format!("budget-member-{device}"));
            let id = format!("s{sticker}-{device}");
            let (status, _) = post_from(&state, "a", &to, &id, 40_300).await;
            assert_eq!(status, StatusCode::ACCEPTED, "sticker {sticker}");
            let (status, _) = post_from(&state, "a", &to, &format!("t{id}"), 2048).await;
            assert_eq!(status, StatusCode::ACCEPTED, "text {sticker}");
        }
    }
}

/// The measure is said with the capabilities; when much is waiting at the relay it is back to
/// what it was, and so is what is said.
#[tokio::test]
async fn the_measure_for_large_envelopes_is_told_and_shrinks_when_the_relay_fills_up() {
    let state = AppState::new(server::Config {
        max_queue_bytes: 0, // the least there is
        ..Default::default()
    });
    let told = async || {
        let req = Request::builder().uri("/v1/capabilities");
        let req = req.body(Body::empty()).unwrap();
        let resp = app(state.clone()).oneshot(req).await.unwrap();
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await;
        let v: Value = serde_json::from_slice(&body.unwrap()).unwrap();
        assert!(v["capabilities"].is_array(), "as every client reads it");
        v[protocol_types::LIMITS][protocol_types::LIMIT_LARGE_BYTES].as_u64()
    };
    assert_eq!(told().await, Some(LARGE_BYTES_PER_MINUTE));
    let big = 60 * 1024;
    for ip in ["a", "b"] {
        until_refused(&state, ip, big, |i| mailbox(&format!("fill-{ip}-{i}"))).await;
    }
    assert_eq!(told().await, Some(LARGE_BYTES_UNDER_PRESSURE));
    let (taken, _) = until_refused(&state, "c", big, |i| mailbox(&format!("fill-c-{i}"))).await;
    assert!(taken * big as u64 <= LARGE_BYTES_UNDER_PRESSURE);
    assert!(taken >= 55, "{taken}");
    let text = post_from(&state, "c", &mailbox("fill-text"), "text", 700).await;
    assert_eq!(text.0, StatusCode::ACCEPTED);
}

/// The KT reads keep their own budget: a chat that spent its envelopes can still resolve
/// a contact, a KT-read flood is still refused (with Retry-After), and spending it does
/// not stop the messages.
#[tokio::test]
async fn kt_reads_and_envelopes_have_separate_budgets() {
    let state = AppState::default();
    let ana = register(&state, "budget-sep").await;
    let to = mailbox("budget-sep-peer");
    for i in 0..MESSAGES_PER_MINUTE {
        assert_eq!(
            post_envelope(&state, &to, &format!("s{i}"), 16).await.0,
            StatusCode::ACCEPTED
        );
    }
    assert_eq!(
        post_envelope(&state, &to, "over", 16).await.0,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        get(&state, &format!("/v1/kt/proof/{ana}")).await.0,
        StatusCode::OK
    );

    let fresh = AppState::default();
    let ben = register(&fresh, "budget-sep-2").await;
    for _ in 1..KT_READS_PER_MINUTE {
        assert_eq!(
            get(&fresh, &format!("/v1/kt/proof/{ben}")).await.0,
            StatusCode::OK
        );
    }
    let (status, retry_after) = get(&fresh, &format!("/v1/kt/roster/{ben}")).await;
    assert_ne!(
        status,
        StatusCode::TOO_MANY_REQUESTS,
        "the last read inside the budget"
    );
    let (status, retry_after_2) = get(&fresh, "/v1/kt/sth").await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(retry_after.is_none());
    assert!(retry_after_2.is_some_and(|w| (1..=60).contains(&w)));
    assert_eq!(
        post_envelope(&fresh, &to, "still-fine", 16).await.0,
        StatusCode::ACCEPTED
    );
}
