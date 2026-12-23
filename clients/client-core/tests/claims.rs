//! Whose a device is, over a real log: a key belongs to the device whose signing key it vouches
//! for (`history::claims`, whose own tests go through the cases one by one). Carol renames,
//! links devices, gives her name up; max is another account.

use client_core::{Client, ClientError, History, InboundEvent};
use crypto_core::{create_account_with_username, Account};
use kt_log::{DeviceRecord, KtEntry, KtRosterEntry, PRIMARY_DEVICE_ID};
use server::{app, AppState};

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn key(a: &Account) -> String {
    a.ratchet_ref().identity_key()
}

fn account(name: &str) -> Account {
    create_account_with_username(name, "A-Password-of-123!")
        .unwrap()
        .0
}

/// A relay where a released name can be taken over at once.
async fn relay() -> (Client, AppState) {
    let state = AppState::new(server::Config {
        release_grace_secs: 0,
        ..server::Config::default()
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let serving = state.clone();
    tokio::spawn(async move {
        axum::serve(listener, app(serving).into_make_service())
            .await
            .unwrap();
    });
    let base = format!("http://{addr}");
    let pinned = Client::fetch_kt_pubkey(&base, None).await.unwrap();
    let client = Client::new(&base, format!("ws://{addr}/v1/ws"), &pinned);
    (client, state)
}

async fn registered(client: &Client, name: &str) -> Account {
    let mut a = account(name);
    client.register(&mut a, 5).await.unwrap();
    a
}

/// `bob`'s history as an unlock leaves it: he knows his own keys.
fn history_of(bob: &Account) -> History {
    let mut h = History::new();
    h.know_this_device(&key(bob), &bob.ratchet_ref().signing_key());
    h
}

/// A log with a binding of `signer`'s name to `named`, and a roster of it with `others`, every
/// key beside `signer`'s own signing key. (Binding at `seq`: 0 for a new name, more to claim a
/// released one.)
fn in_the_log(state: &AppState, signer: &Account, named: &str, others: &[&str], seq: u64) {
    let hash = signer.identity_hash().as_str().to_string();
    let signing = signer.ratchet_ref().signing_key();
    let sign = |p: &[u8]| signer.ratchet_ref().sign(p);
    let binding = if seq == 0 {
        KtEntry::new_claim(hash.clone(), named.into(), signing.clone(), now(), sign)
    } else {
        KtEntry::new_reclaim(
            seq,
            hash.clone(),
            named.into(),
            signing.clone(),
            now(),
            sign,
        )
    };
    let record = |id: &str, key: &str| {
        DeviceRecord::new(&hash, id.into(), key.into(), signing.clone(), now(), sign)
    };
    let mut devices = vec![record(PRIMARY_DEVICE_ID, named)];
    for (n, key) in others.iter().enumerate() {
        devices.push(record(&format!("c{n}").repeat(16), key));
    }
    let roster = KtRosterEntry::new(0, hash.clone(), devices, now(), sign);
    let mut relay = state.inner.lock().unwrap();
    relay.kt.append(binding).unwrap();
    relay.kt.append_roster(roster).unwrap();
}

fn text(device: &str, name: &str, body: &str) -> InboundEvent {
    InboundEvent::Message {
        sender_identity_key: device.into(),
        sender_username: name.into(),
        msg_id: format!("{device}:{body}"),
        body: body.into(),
        sent_at: now(),
        reply: None,
        expire_secs: None,
        forwarded: false,
        sticker: None,
    }
}

/// An event as the app takes it: held and the name resolved when the sender is not placed
/// yet, then applied — unless the keys published for the name do not belong together: then it
/// goes on waiting. Returns whether it was held.
async fn deliver(client: &Client, h: &mut History, event: InboundEvent) -> bool {
    let (device, name) = event.attribution_claim().expect("carries a name");
    h.note_introduction(device, name);
    let held = h
        .device_resolution_candidate(device, name)
        .or_else(|| h.name_to_check(device, name));
    if let Some(name) = &held {
        match client.resolve_account_devices(h, name).await {
            Err(ClientError::OtherSigner(_)) => return true,
            found => found.unwrap(),
        };
        for name in h.names_to_settle() {
            client.resolve_account_devices(h, &name).await.unwrap();
        }
    }
    h.apply(&event);
    held.is_some()
}

fn bodies(h: &History, peer: &str) -> Vec<String> {
    h.messages(peer)
        .iter()
        .filter(|m| !m.system)
        .map(|m| m.body.clone())
        .collect()
}

/// A requester's roster has a key that goes with carol's account, or with bob's own: what their
/// other device writes stays theirs.
#[tokio::test]
async fn a_strangers_device_stays_the_strangers() {
    for own_key in [false, true] {
        let (client, state) = relay().await;
        let (carol, bob) = (
            registered(&client, "carol").await,
            registered(&client, "bob").await,
        );
        let mut h = history_of(&bob);
        h.pin_contact("carol", &key(&carol), true);
        let named = if own_key { key(&bob) } else { key(&carol) };

        in_the_log(&state, &account("max"), &named, &["phone-2"], 0);
        assert!(!deliver(&client, &mut h, text("phone-1", "max", "first")).await);
        assert!(h.request_pending_for_key("phone-1"));
        assert!(deliver(&client, &mut h, text("phone-2", "max", "second")).await);

        assert_eq!(h.attribute_device("phone-2"), "phone-2");
        assert!(!h.is_own_device("phone-2"));
        assert_eq!(bodies(&h, &named), Vec::<String>::new());
        assert!(!h.request_pending_for_key("phone-2"));
        // Carol's next message is carol's, and so is what her new laptop writes.
        assert!(!deliver(&client, &mut h, text(&key(&carol), "carol", "it is me")).await);
        assert_eq!(bodies(&h, &key(&carol)), ["it is me"]);
    }
}

/// Carol gave her name up, and the keys the log has for it now do not belong together. No key
/// change could be shown for that: nothing is sealed to the name any more.
#[tokio::test]
async fn a_name_whose_keys_do_not_belong_together_gets_no_messages() {
    let (client, state) = relay().await;
    let mut carol = registered(&client, "carol").await;
    let mut bob = registered(&client, "bob").await;
    let mut h = history_of(&bob);
    let contact = client.add_contact(&mut bob, "carol").await.unwrap();
    h.pin_contact("carol", &contact.identity_key, true);
    client
        .prepare_text_fanout(&mut bob, &mut h, &contact, "hi", None, false)
        .await
        .unwrap();

    let was = carol.identity_hash().as_str().to_string();
    carol.rename("caz").unwrap();
    client.register(&mut carol, 5).await.unwrap();
    client.release_username(&carol, "carol").await.unwrap();

    let max = account("carol");
    assert_eq!(max.identity_hash().as_str(), was);
    let mut phone = account("carol");
    // The chain so far: carol's claim (0), her release (1).
    in_the_log(&state, &max, &key(&carol), &[&key(&phone)], 2);
    let id = "c0".repeat(16);
    let _ = client
        .replenish_device_keys(&mut phone, "carol", &id, 5)
        .await;

    // Asked now rather than reused from a moment ago.
    let found = client.resolve_account_devices(&mut h, "carol").await;
    assert!(
        matches!(found, Err(ClientError::OtherSigner(_))),
        "{found:?}"
    );
    let sent = client
        .prepare_text_fanout(&mut bob, &mut h, &contact, "for carol", None, false)
        .await;
    assert!(sent.is_err(), "sealed for {:?}", sent.map(|f| f.immediate));
    assert_eq!(h.attribute_device(&key(&phone)), key(&phone));

    // Carol is found under her new name, as the same contact.
    let caz = client
        .add_contact_checked(&mut bob, "caz", None)
        .await
        .unwrap();
    assert!(matches!(caz, client_core::ContactOutcome::New(c) if c.identity_key == key(&carol)));
    client.resolve_account_devices(&mut h, "caz").await.unwrap();
    assert_eq!(h.borrowed_key("caz", &key(&carol)), None);
}

/// Carol changes her username, then links a laptop under the new one. Bob has not heard of
/// the change: the laptop's first message still reaches her conversation.
#[tokio::test]
async fn a_laptop_linked_after_a_rename_is_the_same_contacts() {
    for asked_before in [false, true] {
        let (client, _) = relay().await;
        let mut carol = registered(&client, "carol").await;
        let bob = registered(&client, "bob").await;
        let mut h = history_of(&bob);
        h.pin_contact("carol", &key(&carol), true);
        if asked_before {
            client
                .resolve_account_devices(&mut h, "carol")
                .await
                .unwrap();
        }
        assert!(!deliver(&client, &mut h, text(&key(&carol), "carol", "one")).await);

        carol.rename("caz").unwrap();
        client.register(&mut carol, 5).await.unwrap();
        client.release_username(&carol, "carol").await.unwrap();
        let mut laptop = account("caz");
        let request = client.create_link_request(&laptop);
        let mut carols = history_of(&carol);
        client
            .authorize_link(&carol, &mut carols, &request, "A-Password-of-123!")
            .await
            .unwrap();
        let linked = client
            .complete_link(&mut laptop, &request, "A-Password-of-123!")
            .await
            .unwrap();
        assert!(linked.history.is_own_device(&key(&laptop)));

        // The phone writes under the new name, then the laptop does.
        deliver(&client, &mut h, text(&key(&carol), "caz", "two")).await;
        assert!(deliver(&client, &mut h, text(&key(&laptop), "caz", "three")).await);
        assert_eq!(bodies(&h, &key(&carol)), ["one", "two", "three"]);
        assert!(!deliver(&client, &mut h, text(&key(&laptop), "caz", "four")).await);
    }
}

/// A released name with a new owner, with keys of their own: a key change to accept,
/// after which the new owner's devices are the new owner's, and the old one's are not.
#[tokio::test]
async fn a_name_with_a_new_owner_works_once_the_change_is_accepted() {
    let (client, _) = relay().await;
    let mut carol = registered(&client, "carol").await;
    let mut bob = registered(&client, "bob").await;
    let mut h = history_of(&bob);
    let old = client.add_contact(&mut bob, "carol").await.unwrap();
    h.pin_contact("carol", &old.identity_key, false);
    client
        .resolve_account_devices(&mut h, "carol")
        .await
        .unwrap();
    carol.rename("caz").unwrap();
    client.register(&mut carol, 5).await.unwrap();
    client.release_username(&carol, "carol").await.unwrap();

    let mut zoe = registered(&client, "carol").await;
    let mut laptop = account("carol");
    let request = client.create_link_request(&laptop);
    let mut zoes = history_of(&zoe);
    client
        .authorize_link(&zoe, &mut zoes, &request, "A-Password-of-123!")
        .await
        .unwrap();
    client
        .complete_link(&mut laptop, &request, "A-Password-of-123!")
        .await
        .unwrap();
    // Accepting the changed key pins it.
    let new = client.add_contact(&mut bob, "carol").await.unwrap();
    assert_eq!(new.identity_key, key(&zoe));
    h.pin_contact("carol", &new.identity_key, false);
    let fan = client
        .prepare_text_fanout(&mut bob, &mut h, &new, "hello", None, false)
        .await
        .unwrap();
    assert_eq!(fan.immediate.len(), 2);
    client.post_envelopes(&fan.immediate).await.unwrap();
    assert_eq!(client.fetch_inbox(&mut zoe).await.unwrap().len(), 2); // a hello of the laptop's
    assert!(!deliver(&client, &mut h, text(&key(&laptop), "carol", "from zoe")).await);
    assert_eq!(bodies(&h, &key(&zoe)), ["from zoe"]);
    assert!(bodies(&h, &key(&carol)).is_empty());
}

/// Carol, a verified contact, gives her name up. What bob knows her key was bound to counts before
/// what her old name, which is max's now, and another of his say about it.
#[tokio::test]
async fn what_a_key_was_bound_to_counts_before_what_its_old_name_says() {
    let (client, state) = relay().await;
    let mut carol = registered(&client, "carol").await;
    let bob = registered(&client, "bob").await;
    let mut h = history_of(&bob);
    h.pin_contact("carol", &key(&carol), true);
    client
        .resolve_account_devices(&mut h, "carol")
        .await
        .unwrap();
    deliver(&client, &mut h, text(&key(&carol), "carol", "it is me")).await;
    // Bob does not hear of the change.
    carol.rename("caz").unwrap();
    client.register(&mut carol, 5).await.unwrap();
    client.release_username(&carol, "carol").await.unwrap();

    let mut max = account("carol");
    let (own_key, old_key) = (key(&max), key(&carol));
    in_the_log(&state, &max, &own_key, &["phone", &old_key], 2);
    max.rename("max").unwrap();
    in_the_log(&state, &max, &old_key, &["phone"], 0);

    deliver(&client, &mut h, text("phone", "carol", "x")).await;
    deliver(&client, &mut h, text("phone", "max", "y")).await;
    assert!(h.contact_verified("carol"));
    assert_eq!(bodies(&h, &old_key), ["it is me"]);
    assert_eq!(h.attribute_device("phone"), own_key);
}
