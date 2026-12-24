//! Edits and deletions of 1:1 messages against the real relay, both accounts on two devices:
//! every device that has the message hears of it, whichever device made it, in whatever order
//! things arrive, and one linked meanwhile too.

use client_core::history::Change;
use client_core::{Client, Contact, Direction, Envelope, History};
use crypto_core::{create_account_with_username, Account};

mod common;

/// An account on one of its devices.
struct Device {
    client: Client,
    account: Account,
    history: History,
}

const PASSWORD: &str = "Some-Password-123!";

async fn client_for(base: &str, ws: &str) -> Client {
    let pinned = Client::fetch_kt_pubkey(base, None).await.unwrap();
    Client::new(base, ws, &pinned)
}

impl Device {
    async fn new(name: &str, base: (&str, &str)) -> Self {
        let client = client_for(base.0, base.1).await;
        let (mut account, _) = create_account_with_username(name, PASSWORD).unwrap();
        client.register(&mut account, 20).await.unwrap();
        Device {
            client,
            account,
            history: History::new(),
        }
    }

    /// Link another device to this account.
    async fn link(&mut self, base: (&str, &str)) -> Device {
        let client = client_for(base.0, base.1).await;
        let name = self.account.account_id().to_string();
        let (mut account, _) = create_account_with_username(&name, "Other-Password-9!").unwrap();
        let req = client.create_link_request(&account);
        self.client
            .authorize_link(&self.account, &mut self.history, &req, PASSWORD)
            .await
            .unwrap();
        let linked = client
            .complete_link(&mut account, &req, PASSWORD)
            .await
            .unwrap();
        assert!(linked.history_synced);
        Device {
            client,
            account,
            history: linked.history,
        }
    }

    fn key(&self) -> String {
        self.account.ratchet_ref().identity_key()
    }

    async fn post(&mut self, envelopes: Vec<Envelope>) {
        self.client.post_envelopes(&envelopes).await.unwrap();
        for env in &envelopes {
            self.history.outbox_accepted(env);
        }
    }

    /// Send `body` to every device of `to`'s and our own others; the message's id.
    async fn send(&mut self, to: &Contact, body: &str) -> String {
        let fan = self
            .client
            .prepare_text_fanout(&mut self.account, &mut self.history, to, body, None, false)
            .await
            .unwrap();
        let mut all = fan.immediate;
        all.extend(fan.deferred);
        self.post(all).await;
        let peer = &to.identity_key;
        self.history
            .record(peer, Direction::Outgoing, &fan.msg_id, body, fan.sent_at);
        fan.msg_id
    }

    /// The change made here, said to the devices known (`known`), then to those the relay knows.
    async fn change(&mut self, to: &Contact, change: Change) -> (usize, usize) {
        let known = self
            .client
            .say_change(&mut self.account, &mut self.history, to, change, true)
            .unwrap();
        let me = self.account.account_id().to_string();
        let routes = self
            .client
            .fetch_fan_routes(&to.username, &me)
            .await
            .unwrap();
        routes.pin(&mut self.history).unwrap();
        let missing = routes.missing(&self.client, &self.account, &self.history.self_device_id());
        let fetched = self.client.fetch_device_bundles(&missing).await;
        self.client
            .install_device_sessions(&mut self.account, &fetched);
        for c in self.history.pending_changes().to_vec() {
            let without = self
                .client
                .complete_change(&routes, &mut self.account, &mut self.history, &c)
                .unwrap();
            assert_eq!(without, 0);
        }
        assert!(self.history.pending_changes().is_empty());
        let out = self.history.outbox_due(u64::MAX);
        self.post(out.clone()).await;
        (known, out.len())
    }

    /// Take what is in this device's mailbox; a primary device passes on what it has to.
    async fn reads(&mut self) {
        let mut sub = self
            .client
            .subscribe_device(
                &self.account,
                self.account.account_id(),
                &self.history.self_device_id(),
            )
            .await
            .unwrap();
        while let Ok(Ok(Some(text))) =
            tokio::time::timeout(std::time::Duration::from_millis(1500), sub.next_frame()).await
        {
            match client_core::decode_frame(&text, &mut self.account) {
                client_core::Decoded::Event {
                    mut event,
                    ack_msg_id,
                } => {
                    self.history.note_upto(&mut event);
                    // A device nobody here has heard of, which says whose it is: look it up, as a
                    // shell does. (What it changed is kept meanwhile.)
                    let unknown = event.attribution_claim().and_then(|(key, name)| {
                        self.history.device_resolution_candidate(key, name)
                    });
                    self.history.apply(&event);
                    if let Some(name) = unknown {
                        self.client
                            .resolve_account_devices(&mut self.history, &name)
                            .await
                            .unwrap();
                    }
                    self.client
                        .forward_inbound(&mut self.account, &mut self.history, &event)
                        .unwrap();
                    sub.ack(&ack_msg_id).await.unwrap();
                }
                client_core::Decoded::Ready => {}
                other => panic!("not opened: {other:?}"),
            }
        }
        sub.close().await;
        let pass_on = self.history.outbox_due(u64::MAX);
        self.post(pass_on).await;
    }

    fn shows(&self, peer: &str) -> Vec<&str> {
        self.history
            .messages(peer)
            .iter()
            .map(|m| m.body.as_str())
            .collect()
    }
}

#[tokio::test]
async fn an_edit_and_a_deletion_reach_every_device_that_has_the_message() {
    let (base, ws, _state) = common::spawn_relay().await;
    let base = (base.as_str(), ws.as_str());
    let mut phone = Device::new("alice", base).await;
    let mut bob = Device::new("bob", base).await;
    let (alice_key, bob_key) = (phone.key(), bob.key());
    let contact = phone
        .client
        .add_contact(&mut phone.account, "bob")
        .await
        .unwrap();
    phone.history.pin_contact("bob", &bob_key, false);
    bob.history.pin_contact("alice", &alice_key, false);
    let mut laptop = phone.link(base).await;
    let mut bobs_laptop = bob.link(base).await;

    let kept = phone.send(&contact, "teh").await;
    let gone = phone.send(&contact, "oops").await;
    for d in [&mut laptop, &mut bob, &mut bobs_laptop] {
        d.reads().await;
    }
    assert_eq!(laptop.shows(&bob_key), ["teh", "oops"]);
    assert_eq!(bobs_laptop.shows(&alice_key), ["teh", "oops"]);

    // Bob links a tablet: it takes the messages over with his history. Our phone has not heard.
    let mut tablet = bob.link(base).await;
    assert_eq!(tablet.shows(&alice_key), ["teh", "oops"]);
    let (known, all) = phone.change(&contact, Change::edit(&kept, "the")).await;
    assert_eq!((known, all), (3, 4), "and the tablet, once asked for");
    phone
        .history
        .edit_local(&bob_key, &Change::edit(&kept, "the"), "");

    // The laptop deletes what the phone sent. It never wrote to Bob: it knows nobody there, and
    // nobody there knows it.
    let (known, all) = laptop.change(&contact, Change::delete(&gone)).await;
    assert!(known < all && all == 4, "{known} of {all}");
    laptop.history.delete_message_for_everyone(&bob_key, &gone);
    for d in [
        &mut phone,
        &mut laptop,
        &mut bob,
        &mut bobs_laptop,
        &mut tablet,
    ] {
        d.reads().await;
    }
    for d in [&phone, &laptop] {
        assert_eq!(d.shows(&bob_key), ["the"]);
    }
    for d in [&bob, &bobs_laptop, &tablet] {
        assert_eq!(d.shows(&alice_key), ["the"]);
    }

    // The whole conversation.
    let upto = phone.history.conversation_upto(&bob_key, 0);
    phone
        .change(&contact, Change::delete_conversation(Some(upto)))
        .await;
    phone.history.delete_conversation(&bob_key);
    for d in [&mut laptop, &mut bob, &mut bobs_laptop, &mut tablet] {
        d.reads().await;
    }
    assert!(phone.shows(&bob_key).is_empty() && laptop.shows(&bob_key).is_empty());
    for d in [&bob, &bobs_laptop, &tablet] {
        assert!(d.shows(&alice_key).is_empty());
    }
}

/// Bob's primary device was off while the message came and was deleted. His laptop had both;
/// what the primary passes on when it is back does not undo that.
#[tokio::test]
async fn a_primary_device_that_was_away_does_not_bring_a_deleted_message_back() {
    let (base, ws, _state) = common::spawn_relay().await;
    let base = (base.as_str(), ws.as_str());
    let mut alice = Device::new("alice", base).await;
    let mut bob = Device::new("bob", base).await;
    let alice_key = alice.key();
    let contact = alice
        .client
        .add_contact(&mut alice.account, "bob")
        .await
        .unwrap();
    bob.history.pin_contact("alice", &alice_key, false);
    let mut laptop = bob.link(base).await;

    let id = alice.send(&contact, "oops").await;
    laptop.reads().await;
    alice.change(&contact, Change::delete(&id)).await;
    laptop.reads().await;
    assert!(laptop.shows(&alice_key).is_empty());
    bob.reads().await; // the message, passed on, and its deletion
    laptop.reads().await;
    assert!(laptop.shows(&alice_key).is_empty());
    assert!(bob.shows(&alice_key).is_empty());
}

/// Both of alice's devices edit one message, neither having heard of the other's edit: she and
/// Bob end with the same words on every device, whose ever arrived last where.
#[tokio::test]
async fn two_edits_made_at_once_end_the_same_everywhere() {
    let (base, ws, _state) = common::spawn_relay().await;
    let base = (base.as_str(), ws.as_str());
    let mut phone = Device::new("alice", base).await;
    let mut bob = Device::new("bob", base).await;
    let (alice_key, bob_key) = (phone.key(), bob.key());
    let contact = phone
        .client
        .add_contact(&mut phone.account, "bob")
        .await
        .unwrap();
    phone.history.pin_contact("bob", &bob_key, false);
    bob.history.pin_contact("alice", &alice_key, false);
    let mut laptop = phone.link(base).await;
    let mut bobs_laptop = bob.link(base).await;
    let id = phone.send(&contact, "teh").await;
    for d in [&mut laptop, &mut bob, &mut bobs_laptop] {
        d.reads().await;
    }
    // The phone's is made first, and told last.
    let first = phone.history.new_edit(&bob_key, &id, "from the phone");
    let me = phone.key();
    assert!(phone.history.edit_local(&bob_key, &first, &me));
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let later = laptop.history.new_edit(&bob_key, &id, "from the laptop");
    let me = laptop.key();
    assert!(laptop.history.edit_local(&bob_key, &later, &me));
    laptop.change(&contact, later).await;
    bob.reads().await;
    assert_eq!(bob.shows(&alice_key), ["from the laptop"]);
    phone.change(&contact, first).await;
    for d in [&mut phone, &mut laptop, &mut bob, &mut bobs_laptop] {
        d.reads().await;
    }
    for d in [&phone, &laptop] {
        assert_eq!(d.shows(&bob_key), ["from the laptop"]);
    }
    for d in [&bob, &bobs_laptop] {
        assert_eq!(d.shows(&alice_key), ["from the laptop"]);
    }
}

/// More than the relay takes is refused here, without asking: on the way there it may be cut off
/// instead of answered, and would be tried again for ever.
#[tokio::test]
async fn an_envelope_longer_than_the_relay_takes_is_not_posted() {
    let (base, ws, _state) = common::spawn_relay().await;
    let mut alice = Device::new("alice", (&base, &ws)).await;
    let mut bob = Device::new("bob", (&base, &ws)).await;
    let contact = alice
        .client
        .add_contact(&mut alice.account, "bob")
        .await
        .unwrap();
    let sealed = alice
        .client
        .prepare_message(&mut alice.account, &contact, "hi")
        .unwrap();
    bob.history.pin_contact("alice", &alice.key(), false);
    let mailbox = sealed.envelope.to.as_str().to_string();
    let long = Envelope {
        ciphertext: "x".repeat(470_000),
        ..sealed.envelope.clone()
    };
    // (Asked all the same, it does not take it.)
    let asked = alice.client.post_envelope(&long).await;
    println!("the relay says: {asked:?}");
    assert!(asked.is_err());
    let line = alice.client.mailbox_line(&mailbox).await;
    let posted = alice.client.post_next(&line, &long).await;
    assert!(
        matches!(
            posted,
            client_core::Posted::Refused(client_core::ClientError::TooLong)
        ),
        "{posted:?}"
    );
    let posted = alice.client.post_next(&line, &sealed.envelope).await;
    assert!(matches!(posted, client_core::Posted::In));
    bob.reads().await;
    assert_eq!(bob.shows(&alice.key()), ["hi"]);
}
