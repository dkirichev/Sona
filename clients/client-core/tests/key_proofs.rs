//! Key proofs from one client to another through the real relay: published with whatever an
//! account or device publishes, handed back checked by every resolve; and the way of a name
//! from one key to another.

use axum::http::StatusCode;
use axum::response::IntoResponse;
use client_core::{Client, History, InboundEvent, KeyChain, KeyProofState, ProvenPair};
use crypto_core::{create_account_with_username, Account};
use server::{app, AppState, Config};

/// A relay where a name given up is free at once; `older` answers as one that does not know
/// the requests about key proofs.
async fn relay(older: bool) -> (Client, String) {
    let state = AppState::new(Config {
        release_grace_secs: 0,
        ..Config::default()
    });
    let mut app = app(state);
    if older {
        app = app.layer(axum::middleware::from_fn(
            |req: axum::extract::Request, next: axum::middleware::Next| async move {
                match req.uri().path() {
                    "/v1/kt/key-proofs" => StatusCode::NOT_FOUND.into_response(),
                    path if path.starts_with("/v1/kt/chain/") => {
                        StatusCode::NOT_FOUND.into_response()
                    }
                    _ => next.run(req).await,
                }
            },
        ));
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app.into_make_service())
            .await
            .unwrap();
    });
    let base = format!("http://{addr}");
    let pinned = Client::fetch_kt_pubkey(&base, None).await.unwrap();
    let client = Client::new(&base, format!("ws://{addr}/v1/ws"), pinned);
    (client, base)
}

fn account(name: &str) -> Account {
    create_account_with_username(name, "Some-Password-123!")
        .unwrap()
        .0
}

fn pair(account: &Account) -> ProvenPair {
    let keys = account.ratchet_ref();
    (keys.identity_key(), keys.signing_key())
}

fn key(account: &Account) -> String {
    account.ratchet_ref().identity_key()
}

async fn proven(client: &Client, name: &str) -> Vec<ProvenPair> {
    client.fetch_account_devices(name).await.unwrap().0.proven
}

/// Register as a client that makes no proof does.
async fn register_without(base: &str, account: &Account) {
    let body = serde_json::json!({
        "entry": account.kt_claim_entry(1000),
        "one_time_keys": ["k"],
    });
    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/register"))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success());
}

/// Link a second device to `primary`'s account: the device, its history and its id.
async fn link(
    client: &Client,
    primary: &Account,
    history: &mut History,
) -> (Account, History, String) {
    let mut device = account(primary.account_id());
    let req = client.create_link_request(&device);
    client
        .authorize_link(primary, history, &req, "Some-Password-123!")
        .await
        .unwrap();
    let linked = client
        .complete_link(&mut device, &req, "Some-Password-123!")
        .await
        .unwrap();
    (device, linked.history, req.device_id)
}

#[tokio::test]
async fn every_device_of_an_account_is_proven_to_whoever_looks_it_up() {
    let (client, _) = relay(false).await;
    let mut phone = account("alice");
    client.register(&mut phone, 5).await.unwrap();
    assert_eq!(proven(&client, "alice").await, [pair(&phone)]);

    let mut phone_history = History::new();
    let (mut laptop, mut laptop_history, laptop_id) =
        link(&client, &phone, &mut phone_history).await;
    assert_eq!(
        proven(&client, "alice").await,
        [pair(&phone), pair(&laptop)]
    );
    // Again at the next unlock of either: nothing changes.
    for device in [&phone, &laptop] {
        let own = device.ratchet_ref().key_proof().unwrap();
        assert_eq!(
            client.publish_key_proof(&own).await.unwrap(),
            KeyProofState::Held
        );
    }

    // The laptop's own key leads to the account it is linked to.
    let chain = client.fetch_key_chain("alice", &key(&laptop), false).await;
    let Ok(KeyChain::Bindings(way)) = chain else {
        panic!("a device of it: {chain:?}");
    };
    assert_eq!(way.latest().identity_key, key(&phone));
    assert!(way.same_owner());
    assert_eq!(way.proven, [pair(&phone), pair(&laptop)]);

    // The laptop becomes the primary.
    let before = key(&phone);
    client
        .offer_primary_transfer(&mut phone, &mut phone_history, &laptop_id)
        .await
        .unwrap();
    let mailbox = client.device_mailbox("alice", &laptop_id).unwrap();
    let offer = client.fetch_inbox_as(&mut laptop, &mailbox).await.unwrap();
    let (entry, demoted) = offer
        .iter()
        .find_map(|e| match e {
            InboundEvent::PrimaryTransferOffered { entry, demoted, .. } => {
                Some((entry.clone(), demoted.clone()))
            }
            _ => None,
        })
        .expect("the offer");
    client
        .accept_primary_transfer(&mut laptop, &mut laptop_history, &entry, &demoted)
        .await
        .unwrap();
    assert_eq!(
        proven(&client, "alice").await,
        [pair(&laptop), pair(&phone)]
    );

    // From the phone's key to the laptop's: handed on by the account itself.
    let KeyChain::Bindings(way) = client
        .fetch_key_chain("alice", &before, false)
        .await
        .unwrap()
    else {
        panic!("the name was bound to the phone");
    };
    assert_eq!(way.entries.len(), 2);
    assert_eq!(way.latest().identity_key, key(&laptop));
    assert!(way.same_owner());
    assert_eq!(way.proven, [pair(&phone), pair(&laptop)]);
}

#[tokio::test]
async fn an_account_registered_without_a_proof_hands_it_in_later() {
    let (client, base) = relay(false).await;
    let alice = account("alice");
    register_without(&base, &alice).await;
    let (resolved, _) = client.fetch_account_devices("alice").await.unwrap();
    assert!(resolved.proven.is_empty());
    assert_eq!(resolved.primary_key, key(&alice), "found all the same");

    let own = alice.ratchet_ref().key_proof().unwrap();
    for _ in 0..2 {
        assert_eq!(
            client.publish_key_proof(&own).await.unwrap(),
            KeyProofState::Held
        );
        assert_eq!(proven(&client, "alice").await, [pair(&alice)]);
    }

    // A key the relay does not have: nothing kept.
    let stranger = account("stranger").ratchet_ref().key_proof().unwrap();
    assert_eq!(
        client.publish_key_proof(&stranger).await.unwrap(),
        KeyProofState::NotTaken
    );
}

#[tokio::test]
async fn a_name_that_was_taken_over_has_another_owner() {
    let (client, _) = relay(false).await;
    let mut alice = account("alice");
    client.register(&mut alice, 5).await.unwrap();
    let old_key = key(&alice);
    let same = client.fetch_key_chain("alice", &old_key, false).await;
    let Ok(KeyChain::Bindings(same)) = same else {
        panic!("bound to it now");
    };
    assert_eq!(same.entries.len(), 1);
    assert!(same.same_owner());

    let (laptop, _, _) = link(&client, &alice, &mut History::new()).await;
    client.release_username(&alice, "alice").await.unwrap();
    let mut zoe = account("alice");
    client.register(&mut zoe, 5).await.unwrap();
    let KeyChain::Bindings(way) = client
        .fetch_key_chain("alice", &old_key, true)
        .await
        .unwrap()
    else {
        panic!("the name was bound to it");
    };
    assert_eq!(way.latest().identity_key, key(&zoe));
    assert!(!way.same_owner());
    let chain = client.fetch_key_chain("alice", &key(&laptop), false).await;
    let Ok(KeyChain::Bindings(way)) = chain else {
        panic!("a device of the old owner's: {chain:?}");
    };
    assert_eq!(way.latest().identity_key, key(&zoe));
    assert!(!way.same_owner());

    let never = key(&account("bob"));
    for (name, from) in [("alice", &never), ("nobody", &old_key)] {
        assert_eq!(
            client.fetch_key_chain(name, from, false).await.unwrap(),
            KeyChain::NeverBound
        );
    }
}

/// A relay that knows nothing of key proofs is left alone, and everything else goes on.
#[tokio::test]
async fn an_older_relay_is_asked_and_left_alone() {
    let (client, base) = relay(true).await;
    let alice = account("alice");
    register_without(&base, &alice).await;
    let own = alice.ratchet_ref().key_proof().unwrap();
    assert_eq!(
        client.publish_key_proof(&own).await.unwrap(),
        KeyProofState::Unsupported
    );
    assert_eq!(
        client
            .fetch_key_chain("alice", &key(&alice), false)
            .await
            .unwrap(),
        KeyChain::Unsupported
    );
}
