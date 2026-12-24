//! A message that waits in the history, sealed and posted against the real relay: every
//! device of its recipient gets it once — also one linked while it waited — and none that was
//! revoked; the same envelope posted twice is delivered once, before and after it was taken.

use client_core::history::{Change, Settled, Unsent};
use client_core::{Client, Envelope, History, InboundEvent, Posted};
use crypto_core::{create_account_with_username, Account};

mod common;

async fn client_for(base: &str, ws: &str) -> Client {
    let pinned = Client::fetch_kt_pubkey(base, None).await.unwrap();
    Client::new(base, ws, &pinned)
}

/// An account on one of its devices.
struct Device {
    client: Client,
    account: Account,
    history: History,
}

impl Device {
    /// What is in this device's own mailbox: the texts it opens, by id.
    async fn reads(&mut self) -> Vec<(String, String)> {
        let mut sub = self
            .client
            .subscribe_device(
                &self.account,
                self.account.account_id(),
                &self.history.self_device_id(),
            )
            .await
            .unwrap();
        let mut got = Vec::new();
        while let Ok(Ok(Some(text))) =
            tokio::time::timeout(std::time::Duration::from_millis(1500), sub.next_frame()).await
        {
            match client_core::decode_frame(&text, &mut self.account) {
                client_core::Decoded::Event { event, ack_msg_id } => {
                    self.history.apply(&event);
                    if let InboundEvent::Message { msg_id, body, .. } = event {
                        got.push((msg_id, body));
                    }
                    sub.ack(&ack_msg_id).await.unwrap();
                }
                client_core::Decoded::Ready => {}
                other => panic!("not opened: {other:?}"),
            }
        }
        sub.close().await;
        got
    }
}

fn typed(id: &str, convo: &str, body: &str) -> Unsent {
    serde_json::from_value(serde_json::json!({
        "msg_id": id, "convo": convo, "body": body, "typed_at": 1,
    }))
    .unwrap()
}

impl Device {
    /// One round of a shell's: the recipient's devices asked for, missing sessions opened,
    /// and what waits for `peer` sealed or looked at again.
    async fn seal(&mut self, peer: &str, key: &str) {
        let me = self.account.account_id().to_string();
        let routes = self.client.fetch_fan_routes(peer, &me).await.unwrap();
        routes.pin(&mut self.history).unwrap();
        let missing = routes.missing(&self.client, &self.account, &self.history.self_device_id());
        let fetched = self.client.fetch_device_bundles(&missing).await;
        self.client
            .install_device_sessions(&mut self.account, &fetched);
        for m in self.history.unsent().to_vec() {
            let new = self
                .client
                .seal_unsent(&routes, &mut self.account, &mut self.history, &m, peer)
                .unwrap();
            assert_eq!(m.convo, key);
            if m.sealed.is_some() {
                self.history
                    .recheck_unsent(&m.msg_id, &new.gone, new.copies, 0, 1);
            } else {
                self.history.seal_unsent(&m.msg_id, "", new.copies, 0);
                assert!(self.history.message(key, &m.msg_id).is_some());
            }
        }
    }

    async fn post(&mut self, env: &Envelope) -> Option<Settled> {
        let line = self.client.mailbox_line(env.to.as_str()).await;
        assert!(matches!(
            self.client.post_next(&line, env).await,
            Posted::In
        ));
        self.history.outbox_accepted(env)
    }
}

/// A device of Bob's whose link he approves, as his phone does; finished by [`finish`].
async fn approve(bob: &mut Device, base: (&str, &str), password: &str) -> Linking {
    let client = client_for(base.0, base.1).await;
    let (account, _) = create_account_with_username("bob", password).unwrap();
    let req = client.create_link_request(&account);
    bob.client
        .authorize_link(&bob.account, &mut bob.history, &req, "Bob-Password-456!")
        .await
        .unwrap();
    Linking {
        client,
        account,
        req,
    }
}

struct Linking {
    client: Client,
    account: Account,
    req: client_core::multidevice::LinkRequest,
}

/// The password is typed on it: it has its keys, and what history there was at the approval.
async fn finish(mut l: Linking) -> Device {
    let linked = l
        .client
        .complete_link(&mut l.account, &l.req, "Bob-Password-456!")
        .await
        .unwrap();
    Device {
        client: l.client,
        account: l.account,
        history: linked.history,
    }
}

/// Link another device to Bob's account; its account and its own history.
async fn link(bob: &mut Device, base: (&str, &str), password: &str) -> (Device, String) {
    let linking = approve(bob, base, password).await;
    let id = linking.req.device_id.clone();
    (finish(linking).await, id)
}

#[tokio::test]
async fn a_waiting_message_reaches_every_device_there_is_when_it_goes_once() {
    let (base, ws, _state) = common::spawn_relay().await;
    let base = (base.as_str(), ws.as_str());
    let device = async |name: &str, password: &str| {
        let client = client_for(base.0, base.1).await;
        let (mut account, _) = create_account_with_username(name, password).unwrap();
        client.register(&mut account, 10).await.unwrap();
        Device {
            client,
            account,
            history: History::new(),
        }
    };
    let mut alice = device("alice", "Alice-Password-123!").await;
    let mut bob = device("bob", "Bob-Password-456!").await;
    let contact = alice
        .client
        .add_contact(&mut alice.account, "bob")
        .await
        .unwrap();
    let key = contact.identity_key.clone();
    alice.history.pin_contact("bob", &key, false);

    // Written, and not sealed yet, when Bob links his laptop: sealed for it as well.
    alice.history.queue_unsent(typed("m1", &key, "one"));
    let (mut laptop, _) = link(&mut bob, base, "Laptop-Password-99!").await;
    alice.seal("bob", &key).await;
    let copies = alice.history.outbox_due(u64::MAX);
    assert_eq!(copies.len(), 2);
    // The laptop's copy got in; the primary's waits. Bob links a tablet, and drops nothing.
    let bobs_mailbox = client_core::identity_hash_for("bob");
    let (primary, others): (Vec<_>, Vec<_>) = copies
        .iter()
        .partition(|e| e.to.as_str() == bobs_mailbox.as_str());
    assert!(alice.post(others[0]).await.is_none(), "one still waits");
    let (mut tablet, tablet_id) = link(&mut bob, base, "Tablet-Password-77!").await;
    alice.seal("bob", &key).await;
    let waiting = alice.history.outbox_due(u64::MAX);
    assert_eq!(
        waiting.len(),
        2,
        "the primary's, as it was, and the tablet's"
    );
    assert_eq!(waiting[0].ciphertext, primary[0].ciphertext);
    assert!(alice.post(&waiting[0]).await.is_none());
    assert!(matches!(
        alice.post(&waiting[1]).await,
        Some(Settled::Out(_))
    ));

    // A post whose answer was lost is made again while the relay still holds the message…
    alice.post(&waiting[0]).await;
    let one = vec![("m1".to_string(), "one".to_string())];
    assert_eq!(bob.reads().await, one);
    assert_eq!(laptop.reads().await, one);
    assert_eq!(tablet.reads().await, one);
    // …and after it was taken.
    alice.post(&waiting[0]).await;
    assert!(bob.reads().await.is_empty());

    // Sealed for all three, and the tablet revoked before it went: its copy does not go.
    alice.history.queue_unsent(typed("m2", &key, "two"));
    alice.seal("bob", &key).await;
    bob.client
        .revoke_device(&bob.account, &mut bob.history, &tablet_id)
        .await
        .unwrap();
    alice.seal("bob", &key).await;
    let to: Vec<_> = alice.history.outbox_due(u64::MAX);
    let tablet_mailbox = alice.client.device_mailbox("bob", &tablet_id).unwrap();
    assert_eq!(to.len(), 2);
    assert!(to.iter().all(|e| e.to.as_str() != tablet_mailbox));
    for env in &to {
        alice.post(env).await;
    }
    assert!(alice.history.unsent().is_empty());
    let two = vec![("m2".to_string(), "two".to_string())];
    assert_eq!(bob.reads().await, two);
    assert_eq!(laptop.reads().await, two);
}

/// What is said while Bob is linking a laptop — it is in his roster, and has no keys yet — goes to
/// his phone at once, and to the laptop when it has them: also what was edited since, not what
/// was deleted, and each once.
#[tokio::test]
async fn a_device_still_being_linked_gets_afterwards_what_it_missed() {
    let (base, ws, _state) = common::spawn_relay().await;
    let base = (base.as_str(), ws.as_str());
    let device = async |name: &str, password: &str| {
        let client = client_for(base.0, base.1).await;
        let (mut account, _) = create_account_with_username(name, password).unwrap();
        client.register(&mut account, 10).await.unwrap();
        Device {
            client,
            account,
            history: History::new(),
        }
    };
    let mut alice = device("alice", "Alice-Password-123!").await;
    let mut bob = device("bob", "Bob-Password-456!").await;
    let contact = alice
        .client
        .add_contact(&mut alice.account, "bob")
        .await
        .unwrap();
    let key = contact.identity_key.clone();
    alice.history.pin_contact("bob", &key, false);
    let linking = approve(&mut bob, base, "Laptop-Password-99!").await;
    let laptops = linking.req.record.identity_key.clone();
    for (id, body) in [("m1", "one"), ("m2", "two"), ("m3", "three")] {
        alice.history.queue_unsent(typed(id, &key, body));
    }
    alice.seal("bob", &key).await;
    let copies = alice.history.outbox_due(u64::MAX);
    assert_eq!(copies.len(), 3, "for his phone alone");
    for env in &copies {
        assert!(matches!(alice.post(env).await, Some(Settled::Out(_))));
    }
    let said = |rows: &[(&str, &str)]| -> Vec<(String, String)> {
        let rows = rows.iter();
        rows.map(|(id, body)| (id.to_string(), body.to_string()))
            .collect()
    };
    let all = said(&[("m1", "one"), ("m2", "two"), ("m3", "three")]);
    assert_eq!(bob.reads().await, all);
    assert!(alice.history.owes(&laptops));
    // Nothing to be done for it yet.
    assert!(!alice.pay("bob", &key).await);
    assert!(alice.history.outbox_is_empty() && alice.history.owes(&laptops));
    assert!(alice
        .history
        .edit_local(&key, &Change::edit("m2", "two, edited"), ""));
    alice.history.delete_message(&key, "m3");
    let mut laptop = finish(linking).await;
    assert!(alice.pay("bob", &key).await);
    assert!(!alice.history.owes(&laptops));
    let copies = alice.history.outbox_due(u64::MAX);
    assert_eq!(copies.len(), 2);
    for env in &copies {
        assert!(alice.post(env).await.is_none(), "it was out long ago");
    }
    let missed = said(&[("m1", "one"), ("m2", "two, edited")]);
    assert_eq!(laptop.reads().await, missed);
    assert!(bob.reads().await.is_empty());
    assert!(!alice.pay("bob", &key).await);
}

impl Device {
    /// A round of a shell's for what `peer`'s devices are owed.
    async fn pay(&mut self, peer: &str, key: &str) -> bool {
        let me = self.account.account_id().to_string();
        let routes = self.client.fetch_fan_routes(peer, &me).await.unwrap();
        let missing = routes.missing(&self.client, &self.account, &self.history.self_device_id());
        let fetched = self.client.fetch_device_bundles(&missing).await;
        self.client
            .install_device_sessions(&mut self.account, &fetched);
        assert!(routes.unreachable(&self.account).is_empty());
        self.client
            .seal_owed(
                &routes,
                &mut self.account,
                &mut self.history,
                key,
                peer,
                |m| m,
            )
            .unwrap()
    }
}
