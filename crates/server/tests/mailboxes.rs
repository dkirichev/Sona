//! Whose a mailbox is (`server::mailbox`): a name's mailbox belongs to the keys the log binds the
//! name to, a device's to the device it is derived for, while the relay runs and when it starts.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use crypto_core::ratchet::RatchetEngine;
use kt_log::{CallKeyBinding, DeviceRecord, KtEntry, KtLog, KtRosterEntry, PRIMARY_DEVICE_ID};
use protocol_types::{call_mailbox_hash, device_mailbox_hash, IdentityHash};
use serde_json::{json, Value};
use server::state::{now, DirectoryEntry, PushSub};
use server::{app, AppState, Config, Db};
use tower::ServiceExt;

async fn post_with(state: &AppState, uri: &str, body: Value, code: &str) -> StatusCode {
    let req = Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json")
        .header("x-sona-invite", code)
        .body(Body::from(body.to_string()))
        .unwrap();
    app(state.clone()).oneshot(req).await.unwrap().status()
}

async fn post(state: &AppState, uri: &str, body: Value) -> StatusCode {
    post_with(state, uri, body, "").await
}

fn three() -> (RatchetEngine, RatchetEngine, RatchetEngine) {
    let new = RatchetEngine::new;
    (new(), new(), new())
}

fn name(username: &str) -> String {
    IdentityHash::from_identifier(username).as_str().to_owned()
}

fn mailbox(account: &str, id: &str) -> String {
    let own = device_mailbox_hash(account, id).unwrap();
    own.as_str().to_owned()
}

fn call_mailbox(account: &str, id: &str) -> String {
    let call = call_mailbox_hash(account, id).unwrap();
    call.as_str().to_owned()
}

fn claim(keys: &RatchetEngine, hash: &str) -> KtEntry {
    let (identity, signing) = (keys.identity_key(), keys.signing_key());
    KtEntry::new_claim(hash.into(), identity, signing, 100, |p| keys.sign(p))
}

/// The next entry of a name: from the holder of `from` to `to`.
fn rotation(from: &RatchetEngine, to: &RatchetEngine, hash: &str, seq: u64) -> KtEntry {
    let (identity, signing) = (to.identity_key(), to.signing_key());
    let before = from.signing_key();
    KtEntry::new_rotation(
        seq,
        hash.into(),
        identity,
        signing,
        before,
        200,
        false,
        |p| from.sign(p),
    )
}

async fn register(state: &AppState, entry: &KtEntry) -> StatusCode {
    let body = json!({ "entry": entry, "one_time_keys": [] });
    post(state, "/v1/register", body).await
}

/// A list of an account: its primary and the devices.
fn list(
    account: &RatchetEngine,
    hash: &str,
    seq: u64,
    devices: &[(&str, &RatchetEngine)],
) -> KtRosterEntry {
    let primary = [(PRIMARY_DEVICE_ID, account)];
    let all = primary.iter().chain(devices).map(|(id, keys)| {
        let (identity, signing) = (keys.identity_key(), keys.signing_key());
        DeviceRecord::new(hash, (*id).into(), identity, signing, 200, |p| keys.sign(p))
    });
    KtRosterEntry::new(seq, hash.into(), all.collect(), 300, |p| account.sign(p))
}

async fn publish(state: &AppState, roster: &KtRosterEntry) -> StatusCode {
    post(state, "/v1/kt/roster", json!(roster)).await
}

/// `keys` hands in the call key `call` for the device `id` of `account`.
async fn publish_call(
    state: &AppState,
    account: &str,
    id: &str,
    keys: &RatchetEngine,
    call: &RatchetEngine,
) -> StatusCode {
    let hash = mailbox(account, id);
    let (key, signing, t) = (call.identity_key(), call.signing_key(), now());
    let sign = |p: &[u8]| keys.sign(p);
    let binding = CallKeyBinding::new(account, id.into(), key.clone(), signing, t, sign);
    let nonce = state.lock_inner().challenges.issue(&hash, t);
    let message = protocol_types::call_key_publish_signing_message(&hash, &key, t, &nonce);
    let body = json!({
        "hash": hash, "account_hash": account, "nonce": nonce,
        "signature": keys.sign(&message), "binding": binding,
    });
    post(state, "/v1/callkey", body).await
}

/// With whose keys a mailbox is held.
fn holder(state: &AppState, hash: &str) -> Option<String> {
    let inner = state.lock_inner();
    inner.directory.get(hash).map(|e| e.signing_key.clone())
}

fn keys(engine: &RatchetEngine) -> Option<String> {
    Some(engine.signing_key())
}

fn record(engine: &RatchetEngine) -> DirectoryEntry {
    DirectoryEntry {
        identity_key: engine.identity_key(),
        signing_key: engine.signing_key(),
        one_time_keys: Default::default(),
        fallback_key: None,
    }
}

#[tokio::test]
async fn a_devices_mailbox_is_nobodys_name() {
    let code = "one-invite-code";
    let digest = hex::encode(server::access::token_digest(code));
    let state = AppState::new(Config {
        registration_code_hashes: vec![digest],
        ..Config::default()
    });
    let (alice, tablet, other) = three();
    let (account, id) = (name("alice"), "ab".repeat(16));
    let with_code = |entry: KtEntry, code: &'static str| {
        let body = json!({ "entry": entry, "one_time_keys": [] });
        let state = state.clone();
        async move { post_with(&state, "/v1/register", body, code).await }
    };
    assert_eq!(
        with_code(claim(&alice, &account), code).await,
        StatusCode::OK
    );
    state.lock_inner().used_invites.clear(); // (for the next one)
    let roster = list(&alice, &account, 0, &[(&id, &tablet)]);
    assert_eq!(publish(&state, &roster).await, StatusCode::OK);

    let own = mailbox(&account, &id);
    let size = state.lock_inner().kt.size();
    for hash in [
        own.clone(),
        call_mailbox(&account, &id),
        call_mailbox(&account, PRIMARY_DEVICE_ID),
    ] {
        let refused = with_code(claim(&other, &hash), code).await;
        assert_eq!(refused, StatusCode::CONFLICT);
    }
    assert_eq!(holder(&state, &own), keys(&tablet));
    // Nothing was used up for it: not a place in the log, not the code.
    assert_eq!(state.lock_inner().kt.size(), size);
    assert_eq!(
        with_code(claim(&other, &name("other")), code).await,
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_device_gets_its_mailbox_whoever_claimed_the_hash_before() {
    let state = AppState::default();
    let (alice, tablet, other) = three();
    let call = RatchetEngine::new();
    let (account, id) = (name("alice"), "ab".repeat(16));
    let own = mailbox(&account, &id);
    let calls = call_mailbox(&account, &id);
    for hash in [&own, &calls] {
        assert_eq!(register(&state, &claim(&other, hash)).await, StatusCode::OK);
        let status = publish_call(&state, hash, PRIMARY_DEVICE_ID, &other, &other).await;
        assert_eq!(status, StatusCode::OK);
        let push = PushSub {
            endpoint: "https://push.example/other".into(),
            ..PushSub::default()
        };
        state.lock_inner().push.insert(hash.clone(), push);
    }
    assert_eq!(
        register(&state, &claim(&alice, &account)).await,
        StatusCode::OK
    );
    let roster = list(&alice, &account, 0, &[(&id, &tablet)]);
    assert_eq!(publish(&state, &roster).await, StatusCode::OK);
    let status = publish_call(&state, &account, &id, &tablet, &call).await;
    assert_eq!(status, StatusCode::OK);

    for (hash, theirs) in [(&own, &tablet), (&calls, &call)] {
        assert_eq!(holder(&state, hash), keys(theirs));
        assert!(!state.lock_inner().push.contains_key(hash));
        // The name's next entry is not taken either.
        let next = rotation(&other, &other, hash, 1);
        assert_eq!(register(&state, &next).await, StatusCode::CONFLICT);
        assert_eq!(holder(&state, hash), keys(theirs));
    }
    // A list published again leaves the mailbox, and the call key with it, as they are.
    let again = list(&alice, &account, 1, &[(&id, &tablet)]);
    assert_eq!(publish(&state, &again).await, StatusCode::OK);
    assert_eq!(
        state.lock_inner().call_keys[&own].call_key,
        call.identity_key()
    );
}

#[tokio::test]
async fn a_hash_has_one_spelling() {
    let state = AppState::default();
    let (alice, tablet, other) = three();
    let (account, id) = (name("alice"), "ab".repeat(16));
    assert_eq!(
        register(&state, &claim(&alice, &account)).await,
        StatusCode::OK
    );
    let roster = list(&alice, &account, 0, &[(&id, &tablet)]);
    assert_eq!(publish(&state, &roster).await, StatusCode::OK);
    for hash in [account.to_uppercase(), format!(" {account}")] {
        let bad = StatusCode::BAD_REQUEST;
        assert_eq!(register(&state, &claim(&other, &hash)).await, bad);
        let roster = list(&other, &hash, 0, &[(&id, &other)]);
        assert_eq!(publish(&state, &roster).await, bad);
        let status = publish_call(&state, &hash, &id, &other, &other).await;
        assert_eq!(status, bad);
        for uri in ["/v1/account/delete", "/v1/kt/leaves", "/v1/push/unregister"] {
            let body = json!({ "hash": hash, "nonce": "", "signature": "" });
            assert_eq!(post(&state, uri, body).await, bad, "{uri}");
        }
    }
    assert_eq!(holder(&state, &mailbox(&account, &id)), keys(&tablet));
}

/// The account's own way: other keys, the same keys again, and after a restart.
#[tokio::test]
async fn a_name_goes_on_with_the_keys_it_is_bound_to() {
    let disk = Disk::new();
    let (old, new) = (RatchetEngine::new(), RatchetEngine::new());
    let account = name("alice");
    let state = disk.start();
    let ok = StatusCode::OK;
    assert_eq!(register(&state, &claim(&old, &account)).await, ok);
    let roster = list(&old, &account, 0, &[(&"ab".repeat(16), &new)]);
    assert_eq!(publish(&state, &roster).await, ok);
    drop(state);
    let state = disk.start();
    let moved = rotation(&old, &new, &account, 1);
    assert_eq!(register(&state, &moved).await, ok);
    assert_eq!(holder(&state, &account), keys(&new));
    let roster = list(&new, &account, 1, &[(&"cd".repeat(16), &old)]);
    assert_eq!(publish(&state, &roster).await, ok);
    let again = rotation(&new, &new, &account, 2);
    assert_eq!(register(&state, &again).await, ok);
    drop(state);
    let state = disk.start();
    assert_eq!(holder(&state, &account), keys(&new));
    let own = mailbox(&account, &"cd".repeat(16));
    assert_eq!(holder(&state, &own), keys(&old));
    let again = rotation(&new, &new, &account, 3);
    assert_eq!(register(&state, &again).await, ok);
    // The directory is behind the log: whoever has the name puts it right, and nobody else does.
    let behind = record(&old);
    (state.lock_inner().directory).insert(account.clone(), behind);
    let other = RatchetEngine::new();
    let wrong = rotation(&other, &other, &account, 4);
    assert_ne!(register(&state, &wrong).await, ok);
    assert_eq!(holder(&state, &account), keys(&old));
    let again = rotation(&new, &new, &account, 4);
    assert_eq!(register(&state, &again).await, ok);
    assert_eq!(holder(&state, &account), keys(&new));
}

/// A database may hold names under the hashes of devices' mailboxes, and names in another
/// spelling. They stay in the log; the mailboxes are the devices'.
#[tokio::test]
async fn a_relay_that_starts_gives_the_devices_their_mailboxes() {
    let disk = Disk::new();
    let (alice, tablet, other) = three();
    let (phone, call, bob) = three();
    let (account, one, two) = (name("alice"), "ab".repeat(16), "cd".repeat(16));
    let (own, calls) = (mailbox(&account, &one), call_mailbox(&account, &one));
    let lost = mailbox(&account, &two);
    let bobs = call_mailbox(&name("bob"), PRIMARY_DEVICE_ID);
    let ok = StatusCode::OK;
    {
        let state = disk.start();
        assert_eq!(register(&state, &claim(&alice, &account)).await, ok);
        assert_eq!(register(&state, &claim(&bob, &name("bob"))).await, ok);
        let roster = list(&alice, &account, 0, &[(&one, &tablet), (&two, &phone)]);
        assert_eq!(publish(&state, &roster).await, ok);
        let status = publish_call(&state, &account, &one, &tablet, &call).await;
        assert_eq!(status, ok);
        let inner = state.lock_inner();
        let db = inner.db.as_ref().unwrap();
        for hash in [&own, &calls, &bobs] {
            db.append_kt_entry(&claim(&other, hash)).unwrap();
            db.upsert_directory(hash, &record(&other)).unwrap();
            db.upsert_push(hash, "https://push.example/other").unwrap();
        }
        let shouted = account.to_uppercase();
        db.append_kt_entry(&claim(&other, &shouted)).unwrap();
        db.delete_directory(&lost).unwrap();
    }
    for _ in 0..2 {
        let state = disk.start();
        assert_eq!(state.lock_inner().kt.size(), 7, "all of the log");
        assert_eq!(holder(&state, &own), keys(&tablet));
        assert_eq!(holder(&state, &calls), keys(&call));
        assert_eq!(holder(&state, &lost), keys(&phone));
        assert_eq!(holder(&state, &bobs), None);
        assert_eq!(holder(&state, &account), keys(&alice));
        assert!(state.lock_inner().push.is_empty());
        for hash in [&own, &calls, &bobs] {
            let next = rotation(&other, &other, hash, 1);
            assert_eq!(register(&state, &next).await, StatusCode::CONFLICT);
        }
    }
    let state = disk.start();
    let status = publish_call(&state, &name("bob"), PRIMARY_DEVICE_ID, &bob, &phone).await;
    assert_eq!(status, ok);
    assert_eq!(holder(&state, &bobs), keys(&phone));
}

/// A deleted account's devices do not come back with a restart.
#[tokio::test]
async fn what_was_deleted_stays_deleted() {
    let disk = Disk::new();
    let (alice, tablet) = (RatchetEngine::new(), RatchetEngine::new());
    let (account, id) = (name("alice"), "ab".repeat(16));
    let state = disk.start();
    register(&state, &claim(&alice, &account)).await;
    publish(&state, &list(&alice, &account, 0, &[(&id, &tablet)])).await;
    let nonce = state.lock_inner().challenges.issue(&account, now());
    let message = protocol_types::account_delete_signing_message(&account, &[], &nonce);
    let signature = alice.sign(&message);
    let body = json!({ "hash": account, "nonce": nonce, "signature": signature });
    assert_eq!(
        post(&state, "/v1/account/delete", body).await,
        StatusCode::OK
    );
    drop(state);
    assert!(disk.start().lock_inner().directory.is_empty());
}

struct Disk {
    path: std::path::PathBuf,
    seed: String,
}

impl Disk {
    fn new() -> Self {
        let file = format!("sona-mailboxes-{:016x}.sqlite", rand::random::<u64>());
        Self {
            path: std::env::temp_dir().join(file),
            seed: KtLog::generate().signing_key_seed_b64(),
        }
    }

    fn start(&self) -> AppState {
        let db = Db::open(self.path.to_str().unwrap(), &[7; 32]).unwrap();
        let kt = KtLog::from_seed_b64(&self.seed).unwrap();
        AppState::persistent(Config::default(), kt, db)
    }
}

impl Drop for Disk {
    fn drop(&mut self) {
        for more in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{more}", self.path.display()));
        }
    }
}
