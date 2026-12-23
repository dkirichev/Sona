//! An identity key goes with one signing key: what the relay takes in, what it refuses, and
//! the key proofs it holds and serves — against the real handlers, with the real client keys.
//!
//! Requests without a proof are what clients before key proofs send; every flow of theirs is
//! here in that shape.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use base64::Engine as _;
use crypto_core::ratchet::RatchetEngine;
use kt_log::{DeviceRecord, KeyProof, KtEntry, KtLog, KtRosterEntry, PRIMARY_DEVICE_ID};
use protocol_types::IdentityHash;
use rand::RngCore;
use serde_json::{json, Value};
use server::{app, AppState, Config, Db};
use tower::ServiceExt;

// ─────────────────────────── helpers ───────────────────────────

/// One request, from an address of its own (the relay budgets each).
async fn ask(
    state: &AppState,
    method: &str,
    uri: &str,
    body: Option<Value>,
    from: &str,
) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(uri);
    req = req.header("x-real-ip", from);
    if body.is_some() {
        req = req.header("content-type", "application/json");
    }
    let body = body.map_or(Body::empty(), |b| Body::from(b.to_string()));
    let resp = app(state.clone())
        .oneshot(req.body(body).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    (status, value)
}

fn anyone() -> String {
    let n = rand::rngs::OsRng.next_u32().to_be_bytes();
    format!("{}.{}.{}.{}", n[0], n[1], n[2], n[3])
}

async fn post(state: &AppState, uri: &str, body: Value) -> (StatusCode, Value) {
    ask(state, "POST", uri, Some(body), &anyone()).await
}

async fn get(state: &AppState, uri: &str) -> (StatusCode, Value) {
    ask(state, "GET", uri, None, &anyone()).await
}

/// A relay where a name given up is free at once.
fn relay() -> AppState {
    AppState::new(Config {
        release_grace_secs: 0,
        ..Config::default()
    })
}

fn log_size(state: &AppState) -> usize {
    state.inner.lock().unwrap().kt.size()
}

fn hash_of(name: &str) -> String {
    IdentityHash::from_identifier(name).as_str().to_string()
}

fn device_id(n: u8) -> String {
    format!("{n:02x}").repeat(16)
}

/// The two keys a record names, and who signs it.
struct Keys<'a> {
    identity: String,
    signer: &'a RatchetEngine,
}

fn own(engine: &RatchetEngine) -> Keys<'_> {
    Keys {
        identity: engine.identity_key(),
        signer: engine,
    }
}

/// Keys that are not one device's.
fn mixed<'a>(identity: &RatchetEngine, signer: &'a RatchetEngine) -> Keys<'a> {
    Keys {
        identity: identity.identity_key(),
        signer,
    }
}

fn claim(name: &str, keys: &Keys) -> KtEntry {
    KtEntry::new_claim(
        hash_of(name),
        keys.identity.clone(),
        keys.signer.signing_key(),
        100,
        |p| keys.signer.sign(p),
    )
}

fn hand_on(
    name: &str,
    seq: u64,
    from: &RatchetEngine,
    to: &RatchetEngine,
    released: bool,
) -> KtEntry {
    KtEntry::new_rotation(
        seq,
        hash_of(name),
        to.identity_key(),
        to.signing_key(),
        from.signing_key(),
        200 + seq,
        released,
        |p| from.sign(p),
    )
}

fn take_over(name: &str, seq: u64, keys: &Keys) -> KtEntry {
    KtEntry::new_reclaim(
        seq,
        hash_of(name),
        keys.identity.clone(),
        keys.signer.signing_key(),
        200 + seq,
        |p| keys.signer.sign(p),
    )
}

fn record(name: &str, id: &str, keys: &Keys) -> DeviceRecord {
    DeviceRecord::new(
        &hash_of(name),
        id.into(),
        keys.identity.clone(),
        keys.signer.signing_key(),
        100,
        |p| keys.signer.sign(p),
    )
}

fn roster(
    name: &str,
    seq: u64,
    account: &RatchetEngine,
    devices: Vec<DeviceRecord>,
) -> KtRosterEntry {
    KtRosterEntry::new(seq, hash_of(name), devices, 300, |p| account.sign(p))
}

/// A register request as clients before key proofs send it.
async fn register(state: &AppState, entry: KtEntry) -> (StatusCode, Value) {
    post(
        state,
        "/v1/register",
        json!({ "entry": entry, "one_time_keys": ["k"], "fallback_key": "f" }),
    )
    .await
}

async fn register_proven(
    state: &AppState,
    entry: KtEntry,
    proof: &KeyProof,
) -> (StatusCode, Value) {
    post(
        state,
        "/v1/register",
        json!({ "entry": entry, "one_time_keys": ["k"], "key_proof": proof }),
    )
    .await
}

/// A roster request as clients before key proofs send it.
async fn publish(state: &AppState, roster: &KtRosterEntry) -> (StatusCode, Value) {
    post(state, "/v1/kt/roster", json!(roster)).await
}

async fn publish_proven(
    state: &AppState,
    roster: &KtRosterEntry,
    proofs: &[KeyProof],
) -> (StatusCode, Value) {
    let mut body = json!(roster);
    body["key_proofs"] = json!(proofs);
    post(state, "/v1/kt/roster", body).await
}

async fn hand_in(state: &AppState, proofs: &[KeyProof]) -> Vec<String> {
    let (status, answer) = post(state, "/v1/kt/key-proofs", json!({ "proofs": proofs })).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    serde_json::from_value(answer["results"].clone()).unwrap()
}

/// The proofs served with the binding of `name`.
async fn served(state: &AppState, name: &str) -> Vec<KeyProof> {
    let (status, answer) = get(state, &format!("/v1/kt/proof/{}", hash_of(name))).await;
    assert_eq!(status, StatusCode::OK);
    match answer.get("key_proofs") {
        Some(proofs) => serde_json::from_value(proofs.clone()).unwrap(),
        None => Vec::new(),
    }
}

fn proof(engine: &RatchetEngine) -> KeyProof {
    engine.key_proof().unwrap()
}

const OK: StatusCode = StatusCode::OK;

// ─────────────── every flow of a client that sends no proofs ───────────────

#[tokio::test]
async fn a_rename_and_the_way_back_need_no_proof() {
    let state = relay();
    let alice = RatchetEngine::new();
    assert_eq!(register(&state, claim("alice", &own(&alice))).await.0, OK);
    assert_eq!(register(&state, claim("alicia", &own(&alice))).await.0, OK);
    let release = hand_on("alice", 1, &alice, &alice, true);
    assert_eq!(register(&state, release).await.0, OK);
    // Back to the old name, giving up the new one.
    let back = hand_on("alice", 2, &alice, &alice, false);
    assert_eq!(register(&state, back).await.0, OK);
    let release = hand_on("alicia", 1, &alice, &alice, true);
    assert_eq!(register(&state, release).await.0, OK);
}

#[tokio::test]
async fn a_name_given_up_goes_to_a_new_owner_with_keys_of_their_own() {
    let state = relay();
    let (alice, zoe, laptop) = (
        RatchetEngine::new(),
        RatchetEngine::new(),
        RatchetEngine::new(),
    );
    assert_eq!(register(&state, claim("alice", &own(&alice))).await.0, OK);
    let release = hand_on("alice", 1, &alice, &alice, true);
    assert_eq!(register(&state, release).await.0, OK);
    let taken = take_over("alice", 2, &own(&zoe));
    assert_eq!(register(&state, taken).await.0, OK);
    let devices = vec![
        record("alice", PRIMARY_DEVICE_ID, &own(&zoe)),
        record("alice", &device_id(1), &own(&laptop)),
    ];
    assert_eq!(
        publish(&state, &roster("alice", 0, &zoe, devices)).await.0,
        OK
    );
    // The old owner registers again elsewhere: a deleted account that starts over has new
    // keys, one that only renamed has the old ones.
    assert_eq!(register(&state, claim("alicia", &own(&alice))).await.0, OK);
    assert_eq!(
        register(&state, claim("al", &own(&RatchetEngine::new())))
            .await
            .0,
        OK
    );
}

#[tokio::test]
async fn devices_come_and_go_and_the_primary_moves_there_and_back() {
    let state = relay();
    let (phone, laptop, tablet) = (
        RatchetEngine::new(),
        RatchetEngine::new(),
        RatchetEngine::new(),
    );
    let named = |id: &str, e: &RatchetEngine| record("alice", id, &own(e));
    assert_eq!(register(&state, claim("alice", &own(&phone))).await.0, OK);
    let mut seq = 0;
    let mut epochs = Vec::new();
    let mut epoch = |account: &RatchetEngine, devices: Vec<DeviceRecord>| {
        let r = roster("alice", seq, account, devices);
        seq += 1;
        r
    };
    // Linked, a second one, one unlinked, and linked again with the same keys.
    let (p, l, t) = (
        named(PRIMARY_DEVICE_ID, &phone),
        named(&device_id(1), &laptop),
        named(&device_id(2), &tablet),
    );
    epochs.push(epoch(&phone, vec![p.clone(), l.clone()]));
    epochs.push(epoch(&phone, vec![p.clone(), l.clone(), t.clone()]));
    epochs.push(epoch(&phone, vec![p.clone(), l.clone()]));
    epochs.push(epoch(
        &phone,
        vec![p.clone(), l.clone(), named(&device_id(3), &tablet)],
    ));
    for epoch in &epochs {
        let (status, why) = publish(&state, epoch).await;
        assert_eq!(status, OK, "epoch {}: {why}", epoch.seq);
    }
    // The laptop becomes the primary, then the phone again.
    let moved = hand_on("alice", 1, &phone, &laptop, false);
    assert_eq!(register(&state, moved).await.0, OK);
    let after = epoch(
        &laptop,
        vec![
            named(PRIMARY_DEVICE_ID, &laptop),
            named(&device_id(4), &phone),
        ],
    );
    assert_eq!(publish(&state, &after).await.0, OK);
    let back = hand_on("alice", 2, &laptop, &phone, false);
    assert_eq!(register(&state, back).await.0, OK);
    let after = epoch(&phone, vec![p, named(&device_id(5), &laptop)]);
    assert_eq!(publish(&state, &after).await.0, OK);
}

#[tokio::test]
async fn a_vault_that_outlived_the_relays_log_registers_again() {
    let (phone, laptop) = (RatchetEngine::new(), RatchetEngine::new());
    let devices = || {
        vec![
            record("alice", PRIMARY_DEVICE_ID, &own(&phone)),
            record("alice", &device_id(1), &own(&laptop)),
        ]
    };
    for _ in 0..2 {
        let state = relay();
        assert_eq!(register(&state, claim("alice", &own(&phone))).await.0, OK);
        assert_eq!(
            publish(&state, &roster("alice", 0, &phone, devices()))
                .await
                .0,
            OK
        );
        // And on a relay that has it: the claim is refused as it always was, the
        // continuation taken.
        assert_eq!(
            register(&state, claim("alice", &own(&phone))).await.0,
            StatusCode::CONFLICT
        );
        let again = hand_on("alice", 1, &phone, &phone, false);
        assert_eq!(register(&state, again).await.0, OK);
    }
}

// ─────────────────────────── what is refused ───────────────────────────

#[tokio::test]
async fn an_identity_key_is_taken_with_its_own_signing_key_only() {
    let state = relay();
    let (alice, laptop, other) = (
        RatchetEngine::new(),
        RatchetEngine::new(),
        RatchetEngine::new(),
    );
    assert_eq!(register(&state, claim("alice", &own(&alice))).await.0, OK);
    let devices = vec![
        record("alice", PRIMARY_DEVICE_ID, &own(&alice)),
        record("alice", &device_id(1), &own(&laptop)),
    ];
    assert_eq!(
        publish(&state, &roster("alice", 0, &alice, devices))
            .await
            .0,
        OK
    );
    assert_eq!(register(&state, claim("other", &own(&other))).await.0, OK);
    assert_eq!(register(&state, claim("gone", &own(&alice))).await.0, OK);
    let release = hand_on("gone", 1, &alice, &alice, true);
    assert_eq!(register(&state, release).await.0, OK);
    let before = log_size(&state);

    // In a binding: a key of an account, a key of a linked device; as a claim, a change of
    // keys, and a name taken over.
    for held in [&alice, &laptop] {
        let (status, why) = register(&state, claim("new", &mixed(held, &other))).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(why, json!("this key is registered to another account"));
        let mut changed = hand_on("other", 1, &other, &other, false);
        changed.identity_key = held.identity_key();
        changed.signature = other.sign(&changed.signing_payload());
        assert_eq!(register(&state, changed).await.0, StatusCode::CONFLICT);
    }
    // As the next owner of a name alice gave up.
    let taken = take_over("gone", 2, &mixed(&alice, &other));
    assert_eq!(register(&state, taken).await.0, StatusCode::CONFLICT);
    // In a roster, as a device.
    let devices = vec![
        record("other", PRIMARY_DEVICE_ID, &own(&other)),
        record("other", &device_id(2), &mixed(&laptop, &other)),
    ];
    let (status, _) = publish(&state, &roster("other", 0, &other, devices)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let second = RatchetEngine::new();
    let devices = vec![
        record("other", PRIMARY_DEVICE_ID, &own(&other)),
        record("other", &device_id(2), &mixed(&laptop, &second)),
    ];
    let (status, _) = publish(&state, &roster("other", 0, &other, devices)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(log_size(&state), before, "nothing of it is in the log");

    // The names and keys refused with it are as free as before.
    let fresh = RatchetEngine::new();
    assert_eq!(register(&state, claim("new", &own(&fresh))).await.0, OK);
    let taken = take_over("gone", 2, &own(&fresh));
    assert_eq!(register(&state, taken).await.0, OK);
    let devices = vec![
        record("other", PRIMARY_DEVICE_ID, &own(&other)),
        record("other", &device_id(2), &own(&second)),
    ];
    assert_eq!(
        publish(&state, &roster("other", 0, &other, devices))
            .await
            .0,
        OK
    );
}

/// A name goes to a device of its account, or to keys the log has never seen; to keys that are
/// somebody's already only as that.
#[tokio::test]
async fn a_name_is_handed_on_to_a_device_of_its_own() {
    let state = relay();
    let (alice, laptop, other, tablet) = (
        RatchetEngine::new(),
        RatchetEngine::new(),
        RatchetEngine::new(),
        RatchetEngine::new(),
    );
    for (name, engine) in [("alice", &alice), ("other", &other)] {
        assert_eq!(register(&state, claim(name, &own(engine))).await.0, OK);
    }
    let named = |name: &str, id: &str, e: &RatchetEngine| record(name, id, &own(e));
    let devices = vec![
        named("alice", PRIMARY_DEVICE_ID, &alice),
        named("alice", &device_id(1), &laptop),
    ];
    assert_eq!(
        publish(&state, &roster("alice", 0, &alice, devices))
            .await
            .0,
        OK
    );
    let before = log_size(&state);
    let to = |keys: &RatchetEngine| hand_on("other", 1, &other, keys, false);
    // To an account, to another account's device: with no roster of its own, then with one.
    for keys in [&alice, &laptop] {
        assert_eq!(register(&state, to(keys)).await.0, StatusCode::CONFLICT);
        let (status, _) = register_proven(&state, to(keys), &proof(keys)).await;
        assert_eq!(status, StatusCode::CONFLICT, "nor with their proof");
    }
    assert_eq!(log_size(&state), before);
    let devices = vec![
        named("other", PRIMARY_DEVICE_ID, &other),
        named("other", &device_id(2), &tablet),
    ];
    assert_eq!(
        publish(&state, &roster("other", 0, &other, devices))
            .await
            .0,
        OK
    );
    assert_eq!(register(&state, to(&laptop)).await.0, StatusCode::CONFLICT);
    // To its own device it goes; and that device cannot hand it to one that was unlinked.
    assert_eq!(register(&state, to(&tablet)).await.0, OK);
    let back = hand_on("other", 2, &tablet, &other, false);
    assert_eq!(
        register(&state, back.clone()).await.0,
        StatusCode::CONFLICT,
        "the roster is still the old primary's"
    );
    let devices = vec![
        named("other", PRIMARY_DEVICE_ID, &tablet),
        named("other", &device_id(3), &other),
    ];
    assert_eq!(
        publish(&state, &roster("other", 1, &tablet, devices))
            .await
            .0,
        OK
    );
    assert_eq!(register(&state, back).await.0, OK);
}

#[tokio::test]
async fn a_roster_names_every_key_once() {
    let state = relay();
    let (alice, laptop) = (RatchetEngine::new(), RatchetEngine::new());
    assert_eq!(register(&state, claim("alice", &own(&alice))).await.0, OK);
    let primary = || record("alice", PRIMARY_DEVICE_ID, &own(&alice));
    for twice in [
        // One device under two ids, the primary as a linked one, one signing key for two.
        vec![
            primary(),
            record("alice", &device_id(1), &own(&laptop)),
            record("alice", &device_id(2), &own(&laptop)),
        ],
        vec![primary(), record("alice", &device_id(1), &own(&alice))],
        vec![
            primary(),
            record("alice", &device_id(1), &mixed(&laptop, &alice)),
        ],
    ] {
        let (status, why) = publish(&state, &roster("alice", 0, &alice, twice)).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(why, json!("a key is listed twice"));
    }
    assert_eq!(log_size(&state), 1);
}

#[tokio::test]
async fn a_key_has_one_spelling() {
    let state = relay();
    let (alice, other) = (RatchetEngine::new(), RatchetEngine::new());
    assert_eq!(register(&state, claim("alice", &own(&alice))).await.0, OK);
    let b64 = base64::engine::general_purpose::STANDARD_NO_PAD;
    let mut bytes = b64.decode(alice.identity_key()).unwrap();
    bytes[31] |= 0x80; // ignored by Curve25519: the same key
    let respelled = [
        b64.encode(&bytes),
        format!("{}=", alice.identity_key()),
        format!(" {}", alice.identity_key()),
        b64.encode([0u8; 32]),
        "id".into(),
    ];
    for identity in respelled {
        let keys = Keys {
            identity: identity.clone(),
            signer: &other,
        };
        let (status, _) = register(&state, claim("other", &keys)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{identity}");
        // Nor in a roster.
        let devices = vec![
            record("alice", PRIMARY_DEVICE_ID, &own(&alice)),
            record("alice", &device_id(1), &keys),
        ];
        let (status, _) = publish(&state, &roster("alice", 0, &alice, devices)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{identity}");
    }
    assert_eq!(log_size(&state), 1);
}

#[tokio::test]
async fn a_refused_claim_leaves_its_invite_code_unused() {
    let state = AppState::new(Config {
        registration_code_hashes: vec![
            hex(&server::access::token_digest("code-one-1")),
            hex(&server::access::token_digest("code-two-2")),
        ],
        ..Config::default()
    });
    let with_code = |entry: KtEntry, code: &'static str| {
        let state = state.clone();
        async move {
            let body = json!({ "entry": entry, "one_time_keys": [] });
            let req = Request::builder()
                .method("POST")
                .uri("/v1/register")
                .header("content-type", "application/json")
                .header("x-real-ip", anyone())
                .header("x-sona-invite", code)
                .body(Body::from(body.to_string()))
                .unwrap();
            app(state).oneshot(req).await.unwrap().status()
        }
    };
    let (alice, other) = (RatchetEngine::new(), RatchetEngine::new());
    assert_eq!(
        with_code(claim("alice", &own(&alice)), "code-one-1").await,
        OK
    );
    let refused = claim("other", &mixed(&alice, &other));
    assert_eq!(with_code(refused, "code-two-2").await, StatusCode::CONFLICT);
    assert_eq!(
        with_code(claim("other", &own(&other)), "code-two-2").await,
        OK
    );
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// ─────────────────────────── what a proof changes ───────────────────────────

/// Whoever came first, the holder of a key who shows it is taken with it; from then on nobody
/// else is.
#[tokio::test]
async fn the_holder_of_a_key_is_taken_at_their_word() {
    let state = relay();
    let (alice, other) = (RatchetEngine::new(), RatchetEngine::new());
    let first = claim("other", &mixed(&alice, &other));
    assert_eq!(register(&state, first).await.0, OK, "a key new to the log");
    // Without a proof, or with one that is not about these keys or does not hold, the log
    // decides.
    let mine = claim("alice", &own(&alice));
    assert_eq!(register(&state, mine.clone()).await.0, StatusCode::CONFLICT);
    let mut broken = proof(&alice);
    broken.proof = proof(&other).proof;
    for not_it in [proof(&other), broken] {
        let (status, _) = register_proven(&state, mine.clone(), &not_it).await;
        assert_eq!(status, StatusCode::CONFLICT);
    }
    assert_eq!(register_proven(&state, mine, &proof(&alice)).await.0, OK);
    assert_eq!(served(&state, "alice").await.len(), 1);

    let mut again = hand_on("other", 1, &other, &other, false);
    again.identity_key = alice.identity_key();
    again.signature = other.sign(&again.signing_payload());
    assert_eq!(
        register(&state, again).await.0,
        StatusCode::CONFLICT,
        "whoever came first"
    );
    // The holder goes on as any account, with or without a proof.
    let release = hand_on("alice", 1, &alice, &alice, true);
    assert_eq!(register(&state, release).await.0, OK);
}

/// The same for a device in a roster.
#[tokio::test]
async fn a_linked_device_that_shows_its_key_is_listed() {
    let state = relay();
    let (alice, laptop, other) = (
        RatchetEngine::new(),
        RatchetEngine::new(),
        RatchetEngine::new(),
    );
    assert_eq!(register(&state, claim("alice", &own(&alice))).await.0, OK);
    let first = claim("other", &mixed(&laptop, &other));
    assert_eq!(register(&state, first).await.0, OK);
    let epoch = roster(
        "alice",
        0,
        &alice,
        vec![
            record("alice", PRIMARY_DEVICE_ID, &own(&alice)),
            record("alice", &device_id(1), &own(&laptop)),
        ],
    );
    assert_eq!(publish(&state, &epoch).await.0, StatusCode::CONFLICT);
    let (status, _) = publish_proven(&state, &epoch, &[proof(&alice)]).await;
    assert_eq!(status, StatusCode::CONFLICT, "not the laptop's");
    let proofs = [proof(&alice), proof(&laptop)];
    assert_eq!(publish_proven(&state, &epoch, &proofs).await.0, OK);

    let (_, answer) = get(&state, &format!("/v1/kt/roster/{}", hash_of("alice"))).await;
    let shown: Vec<KeyProof> = serde_json::from_value(answer["key_proofs"].clone()).unwrap();
    assert_eq!(shown, proofs);
}

/// An older client reads an answer without proofs exactly as it was, and with them it finds
/// every field where it was.
#[tokio::test]
async fn answers_grow_a_field_only_when_there_is_a_proof() {
    let state = relay();
    let alice = RatchetEngine::new();
    let fields = |answer: Value| -> Vec<String> {
        let mut names: Vec<_> = answer.as_object().unwrap().keys().cloned().collect();
        names.sort();
        names
    };
    assert_eq!(register(&state, claim("alice", &own(&alice))).await.0, OK);
    let epoch = roster(
        "alice",
        0,
        &alice,
        vec![record("alice", PRIMARY_DEVICE_ID, &own(&alice))],
    );
    assert_eq!(publish(&state, &epoch).await.0, OK);
    let binding = format!("/v1/kt/proof/{}", hash_of("alice"));
    let list = format!("/v1/kt/roster/{}", hash_of("alice"));
    assert_eq!(
        fields(get(&state, &binding).await.1),
        ["entry", "index", "proof_b64", "sth"]
    );
    assert_eq!(
        fields(get(&state, &list).await.1),
        ["index", "proof_b64", "roster", "sth"]
    );
    assert_eq!(hand_in(&state, &[proof(&alice)]).await, ["stored"]);
    assert_eq!(
        fields(get(&state, &binding).await.1),
        ["entry", "index", "key_proofs", "proof_b64", "sth"]
    );
    assert_eq!(
        fields(get(&state, &list).await.1),
        ["index", "key_proofs", "proof_b64", "roster", "sth"]
    );
}

#[tokio::test]
async fn proofs_are_kept_for_keys_in_the_log_and_the_first_stays() {
    let state = relay();
    let (alice, stranger, other) = (
        RatchetEngine::new(),
        RatchetEngine::new(),
        RatchetEngine::new(),
    );
    assert_eq!(register(&state, claim("alice", &own(&alice))).await.0, OK);
    assert!(served(&state, "alice").await.is_empty());

    let first = proof(&alice);
    let mut broken = first.clone();
    broken.signing_key = other.signing_key();
    let results = hand_in(&state, &[proof(&stranger), broken, first.clone()]).await;
    assert_eq!(results, ["unknown", "invalid", "stored"]);
    assert_eq!(served(&state, "alice").await, std::slice::from_ref(&first));

    // Again, and another of the same keys: what is held stays.
    let second = proof(&alice);
    assert_ne!(first, second);
    assert_eq!(
        hand_in(&state, &[first.clone(), second]).await,
        ["stored", "stored"]
    );
    assert_eq!(served(&state, "alice").await, [first]);
    let stats = state.inner.lock().unwrap().kt.pairs().stats();
    assert_eq!(
        (stats.keys, stats.proven),
        (1, 1),
        "nothing for the stranger"
    );

    let nine: Vec<KeyProof> = (0..9).map(|_| proof(&alice)).collect();
    let (status, _) = post(&state, "/v1/kt/key-proofs", json!({ "proofs": nine })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(hand_in(&state, &[]).await.is_empty());
}

#[tokio::test]
async fn handing_in_proofs_is_budgeted_per_client() {
    let state = relay();
    let body = json!({ "proofs": [] });
    let mut taken = 0;
    for _ in 0..30 {
        let (status, _) = ask(
            &state,
            "POST",
            "/v1/kt/key-proofs",
            Some(body.clone()),
            "192.0.2.1",
        )
        .await;
        match status {
            StatusCode::OK => taken += 1,
            other => assert_eq!(other, StatusCode::TOO_MANY_REQUESTS),
        }
    }
    assert_eq!(taken, 20);
}

// ─────────────────────────── the way from one key to another ───────────────────────────

async fn ask_chain(state: &AppState, name: &str, from: &RatchetEngine) -> (StatusCode, Value) {
    let key = from.identity_key().replace('+', "-").replace('/', "_");
    get(
        state,
        &format!("/v1/kt/chain/{}?from_key={key}", hash_of(name)),
    )
    .await
}

async fn chain(state: &AppState, name: &str, from: &RatchetEngine) -> (Vec<KtEntry>, usize) {
    let (status, answer) = ask_chain(state, name, from).await;
    assert_eq!(status, OK, "{answer}");
    let entries = serde_json::from_value(answer["entries"].clone()).unwrap();
    let proofs = answer["key_proofs"].as_array().map_or(0, Vec::len);
    (entries, proofs)
}

#[tokio::test]
async fn the_chain_goes_from_the_last_binding_to_a_key_to_the_one_in_force() {
    let state = relay();
    let (phone, laptop, tablet, zoe) = (
        RatchetEngine::new(),
        RatchetEngine::new(),
        RatchetEngine::new(),
        RatchetEngine::new(),
    );
    let named = |id: &str, e: &RatchetEngine| record("alice", id, &own(e));
    let log = [
        claim("alice", &own(&phone)),
        hand_on("alice", 1, &phone, &laptop, false),
        hand_on("alice", 2, &laptop, &phone, false),
        hand_on("alice", 3, &phone, &phone, true),
        take_over("alice", 4, &own(&zoe)),
    ];
    let first = roster(
        "alice",
        0,
        &phone,
        vec![
            named(PRIMARY_DEVICE_ID, &phone),
            named(&device_id(1), &laptop),
        ],
    );
    let second = roster(
        "alice",
        1,
        &laptop,
        vec![
            named(PRIMARY_DEVICE_ID, &laptop),
            named(&device_id(2), &phone),
            named(&device_id(3), &tablet),
        ],
    );
    assert_eq!(register(&state, log[0].clone()).await.0, OK);
    assert_eq!(publish(&state, &first).await.0, OK);
    // A linked device: from the binding it was linked under, with the roster that says so.
    let (_, answer) = ask_chain(&state, "alice", &laptop).await;
    assert_eq!(answer, json!({ "entries": log[..1], "roster": first }));

    assert_eq!(register(&state, log[1].clone()).await.0, OK);
    assert_eq!(publish(&state, &second).await.0, OK);
    for entry in &log[2..] {
        assert_eq!(register(&state, entry.clone()).await.0, OK);
    }
    assert_eq!(chain(&state, "alice", &phone).await, (log[3..].to_vec(), 0));
    assert_eq!(chain(&state, "alice", &laptop).await.0, log[1..]);
    assert_eq!(chain(&state, "alice", &zoe).await.0, log[4..]);
    let (_, answer) = ask_chain(&state, "alice", &tablet).await;
    assert_eq!(answer, json!({ "entries": log[1..], "roster": second }));

    // Listed once more, under the name's next owner: still followed from the account it joined
    // first.
    let again = roster(
        "alice",
        0,
        &zoe,
        vec![
            named(PRIMARY_DEVICE_ID, &zoe),
            named(&device_id(3), &tablet),
        ],
    );
    assert_eq!(publish(&state, &again).await.0, OK);
    let (_, answer) = ask_chain(&state, "alice", &tablet).await;
    assert_eq!(answer, json!({ "entries": log[1..], "roster": second }));

    // A key the name never had, a key the log never had, a name nobody has: all alike.
    let bob = RatchetEngine::new();
    assert!(chain(&state, "alice", &bob).await.0.is_empty());
    assert_eq!(register(&state, claim("bob", &own(&bob))).await.0, OK);
    assert!(chain(&state, "alice", &bob).await.0.is_empty());
    assert!(chain(&state, "nobody", &phone).await.0.is_empty());

    // With what is proven of the keys on the way.
    hand_in(
        &state,
        &[proof(&phone), proof(&zoe), proof(&tablet), proof(&bob)],
    )
    .await;
    assert_eq!(chain(&state, "alice", &phone).await.1, 2);
    assert_eq!(chain(&state, "alice", &tablet).await.1, 3);

    for malformed in ["", "id", &phone.identity_key()[..40]] {
        let uri = format!(
            "/v1/kt/chain/{}?from_key={}",
            hash_of("alice"),
            malformed.replace(['+', '/'], "_")
        );
        assert_eq!(get(&state, &uri).await.0, StatusCode::BAD_REQUEST);
    }
}

/// It starts at a binding of the key with its own signing key, and one too long to serve is
/// not taken for none.
#[tokio::test]
async fn the_chain_starts_at_the_keys_own_binding() {
    let state = relay();
    let (alice, other) = (RatchetEngine::new(), RatchetEngine::new());
    let log = [
        claim("alice", &own(&alice)),
        hand_on("alice", 1, &alice, &alice, true),
        // Straight into the log: the handlers would not take it.
        take_over("alice", 2, &mixed(&alice, &other)),
        hand_on("alice", 3, &other, &other, false),
    ];
    let append = |entry: KtEntry| state.inner.lock().unwrap().kt.append(entry).unwrap();
    for entry in &log {
        append(entry.clone());
    }
    let (entries, _) = chain(&state, "alice", &alice).await;
    assert_eq!(
        entries,
        log[1..],
        "from alice's own last, the new owner in it"
    );

    for seq in 4..65 {
        append(hand_on("alice", seq, &other, &other, false));
    }
    assert_eq!(chain(&state, "alice", &alice).await.0.len(), 64);
    append(hand_on("alice", 65, &other, &other, false));
    assert_eq!(
        ask_chain(&state, "alice", &alice).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(chain(&state, "alice", &other).await.0.len(), 1);
}

// ─────────────────────────── across a restart ───────────────────────────

struct Disk {
    path: String,
    seed: String,
}

impl Disk {
    fn new() -> Self {
        let mut n = [0u8; 8];
        rand::rngs::OsRng.fill_bytes(&mut n);
        Self {
            path: std::env::temp_dir()
                .join(format!("sona-key-proofs-{}.sqlite", hex(&n)))
                .to_string_lossy()
                .into_owned(),
            seed: KtLog::generate().signing_key_seed_b64(),
        }
    }

    fn db(&self) -> Db {
        Db::open(&self.path, &[7; 32]).unwrap()
    }

    fn start(&self) -> AppState {
        let kt = KtLog::from_seed_b64(&self.seed).unwrap();
        let config = Config {
            release_grace_secs: 0,
            ..Config::default()
        };
        AppState::persistent(config, kt, self.db())
    }
}

impl Drop for Disk {
    fn drop(&mut self) {
        for tail in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{tail}", self.path));
        }
    }
}

#[tokio::test]
async fn proofs_and_what_they_settled_survive_a_restart() {
    let disk = Disk::new();
    let (alice, bob, other) = (
        RatchetEngine::new(),
        RatchetEngine::new(),
        RatchetEngine::new(),
    );
    let (of_alice, of_bob) = (proof(&alice), proof(&bob));
    {
        let state = disk.start();
        assert_eq!(register(&state, claim("bob", &own(&bob))).await.0, OK);
        assert_eq!(
            hand_in(&state, std::slice::from_ref(&of_bob)).await,
            ["stored"]
        );
        let first = claim("other", &mixed(&alice, &other));
        assert_eq!(register(&state, first).await.0, OK);
        let mine = claim("alice", &own(&alice));
        assert_eq!(register_proven(&state, mine, &of_alice).await.0, OK);
    }
    let state = disk.start();
    assert_eq!(log_size(&state), 3);
    assert_eq!(served(&state, "bob").await, [of_bob]);
    assert_eq!(served(&state, "alice").await, [of_alice]);
    // The replay meets the other claim first; the proof still settles it.
    let stats = state.inner.lock().unwrap().kt.pairs().stats();
    assert_eq!((stats.keys, stats.proven, stats.contradicting), (2, 2, 1));
    let mut again = hand_on("other", 1, &other, &other, false);
    again.identity_key = alice.identity_key();
    again.signature = other.sign(&again.signing_payload());
    assert_eq!(register(&state, again).await.0, StatusCode::CONFLICT);
    let release = hand_on("alice", 1, &alice, &alice, true);
    assert_eq!(register(&state, release).await.0, OK);
}

/// Which keys go together is asked of new records. Whatever validly signed ones the disk
/// holds, the relay starts and serves all of them.
#[tokio::test]
async fn a_replay_takes_every_signed_record() {
    let disk = Disk::new();
    let (alice, other) = (RatchetEngine::new(), RatchetEngine::new());
    let odd = Keys {
        identity: "id".into(),
        signer: &other,
    };
    {
        let db = disk.db();
        for entry in [
            claim("alice", &own(&alice)),
            claim("other", &mixed(&alice, &other)),
            claim("odd", &odd),
        ] {
            db.append_kt_entry(&entry).unwrap();
        }
        let twice = roster(
            "alice",
            0,
            &alice,
            vec![
                record("alice", PRIMARY_DEVICE_ID, &own(&alice)),
                record("alice", &device_id(1), &own(&alice)),
            ],
        );
        db.append_kt_roster(&twice).unwrap();
        // A proof that does not hold is not served.
        let mut broken = proof(&alice);
        broken.proof = proof(&other).proof;
        db.put_key_proofs(&[&broken]).unwrap();
    }
    let state = disk.start();
    assert_eq!(log_size(&state), 4);
    let stats = state.inner.lock().unwrap().kt.pairs().stats();
    assert_eq!(
        (
            stats.keys,
            stats.proven,
            stats.contradicting,
            stats.unreadable
        ),
        (1, 0, 1, 1)
    );
    assert_eq!(
        get(&state, &format!("/v1/kt/proof/{}", hash_of("other")))
            .await
            .0,
        OK
    );
    assert!(served(&state, "alice").await.is_empty());
    // And a good one takes its place on disk.
    assert_eq!(hand_in(&state, &[proof(&alice)]).await, ["stored"]);
    drop(state);
    assert_eq!(served(&disk.start(), "alice").await.len(), 1);
}
