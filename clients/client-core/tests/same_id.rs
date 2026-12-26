//! A message sealed twice under its one id, both posted to the real relay: every device it is for
//! shows it once, whichever of the two comes first and whether or not the older one still opens
//! there. To a contact, to a group, and to our own other device.

use client_core::history::Unsent;
use client_core::{Client, Decoded, Envelope, History, Reuse};
use crypto_core::{create_account_with_username, Account};

mod common;

const PASSWORD: &str = "Some-Password-123!";
/// More messages than a device keeps the keys of when they do not come.
const MANY: usize = 45;

struct Device {
    client: Client,
    account: Account,
    history: History,
}

impl Device {
    async fn new(name: &str, base: (&str, &str)) -> Self {
        let pinned = Client::fetch_kt_pubkey(base.0, None).await.unwrap();
        let client = Client::new(base.0, base.1, &pinned);
        let (mut account, _) = create_account_with_username(name, PASSWORD).unwrap();
        client.register(&mut account, 20).await.unwrap();
        let mut history = History::new();
        let ratchet = account.ratchet_ref();
        history.know_this_device(&ratchet.identity_key(), &ratchet.signing_key());
        history.set_request_prefs(false, true);
        Device {
            client,
            account,
            history,
        }
    }

    async fn link(&mut self, base: (&str, &str)) -> Device {
        let pinned = Client::fetch_kt_pubkey(base.0, None).await.unwrap();
        let client = Client::new(base.0, base.1, &pinned);
        let name = self.account.account_id().to_string();
        let (mut account, _) = create_account_with_username(&name, "Other-Password-9!").unwrap();
        let request = client.create_link_request(&account);
        self.client
            .authorize_link(&self.account, &mut self.history, &request, PASSWORD)
            .await
            .unwrap();
        let linked = client.complete_link(&mut account, &request, PASSWORD);
        let mut history = linked.await.unwrap().history;
        history.set_request_prefs(false, true);
        Device {
            client,
            account,
            history,
        }
    }

    /// Seal what waits under `id` to bob's devices and our own others: its envelopes, taken out
    /// of the outbox. (`convo`: bob's key, or the group.)
    async fn seal(&mut self, id: &str, convo: &str, group: bool) -> Vec<Envelope> {
        if self.history.unsent_by_id(id).is_none() {
            let m: Unsent = serde_json::from_value(serde_json::json!({
                "msg_id": id, "convo": convo, "group": group, "body": id, "typed_at": 1,
            }))
            .unwrap();
            self.history.queue_unsent(m);
        }
        let m = self.history.unsent_by_id(id).unwrap().clone();
        let me = self.account.account_id().to_string();
        let routes = if group {
            let to = self.history.members_listed(convo);
            let routes = self.client.fetch_member_routes(&to, &me, Reuse::Never);
            routes.await.unwrap()
        } else {
            self.client.fetch_fan_routes("bob", &me).await.unwrap()
        };
        routes.pin(&mut self.history).unwrap();
        let device = self.history.self_device_id();
        let missing = routes.missing(&self.client, &self.account, &device);
        let fetched = self.client.fetch_device_bundles(&missing).await;
        self.client
            .install_device_sessions(&mut self.account, &fetched);
        let (account, history) = (&mut self.account, &mut self.history);
        let peer = if group { "" } else { "bob" };
        let sealed = self
            .client
            .seal_unsent(&routes, account, history, &m, peer)
            .unwrap();
        let sender = self.account.ratchet_ref().identity_key();
        let sender = if group { sender.as_str() } else { "" };
        self.history.seal_unsent(id, sender, sealed.copies, 0);
        self.history.outbox_due_in_order(u64::MAX)
    }

    async fn post(&mut self, envelopes: &[Envelope]) {
        for envelope in envelopes {
            self.client.post_envelope(envelope).await.unwrap();
            self.history.outbox_accepted(envelope);
        }
    }

    /// Read this device's mailbox as a shell does. How many opened, and how many did not.
    async fn reads(&mut self) -> (usize, usize) {
        let name = self.account.account_id().to_string();
        let device = self.history.self_device_id();
        let sub = self.client.subscribe_device(&self.account, &name, &device);
        let mut sub = sub.await.unwrap();
        let (mut opened, mut not) = (0, 0);
        while let Some(frame) = sub.next_frame().await.unwrap() {
            let id = match client_core::decode_frame(&frame, &mut self.account) {
                Decoded::Event { event, ack_msg_id } => {
                    self.history.note_opened(&ack_msg_id);
                    self.history.apply(&event);
                    opened += 1;
                    ack_msg_id
                }
                Decoded::Ignore { ack_msg_id, .. } => {
                    not += 1;
                    ack_msg_id.unwrap()
                }
                Decoded::Ready => break,
                other => panic!("{other:?}"),
            };
            sub.ack(&id).await.unwrap();
        }
        sub.close().await;
        (opened, not)
    }

    /// How often `body` stands in the thread.
    fn shows(&self, convo: &str, group: bool, body: &str) -> usize {
        let thread = if group {
            &self.history.group(convo).unwrap().messages[..]
        } else {
            self.history.messages(convo)
        };
        thread.iter().filter(|m| m.body == body).count()
    }
}

#[tokio::test]
async fn a_message_sealed_twice_is_shown_once_on_every_device() {
    let (base, ws, state) = common::spawn_relay().await;
    {
        // (Three devices at one address, and a day's work in a minute.)
        let mut inner = state.inner.lock().unwrap();
        let limit = || server::auth::RateLimiter::new(100_000, 60);
        (inner.rate, inner.auth_rate, inner.kt_read_rate) = (limit(), limit(), limit());
    }
    let base = (base.as_str(), ws.as_str());
    let mut alice = Device::new("alice", base).await;
    let mut bob = Device::new("bob", base).await;
    let contact = alice.client.add_contact(&mut alice.account, "bob");
    let contact = contact.await.unwrap();
    let bobs_key = contact.identity_key.clone();
    alice.history.pin_contact("bob", &bobs_key, false);
    let mut laptop = alice.link(base).await;
    let (group, epoch) = alice.client.new_group(&alice.account, "walks", &[contact]);
    for device in [&mut alice, &mut laptop, &mut bob] {
        device.history.adopt_group_epoch(&epoch);
    }
    let alices_key = alice.account.ratchet_ref().identity_key();

    for (convo, is_group) in [(bobs_key.as_str(), false), (group.id.as_str(), true)] {
        // Which goes first, and how many others were sealed between the two.
        for (older_first, others) in [(true, MANY), (false, MANY), (true, 2), (false, 2)] {
            let case = format!("group {is_group}, older first {older_first}, {others} others");
            let id = format!("twice {is_group} {older_first} {others}");
            let older = alice.seal(&id, convo, is_group).await;
            assert_eq!(older.len(), 2, "bob's and the laptop's: {case}");
            alice.history.unseal_unsent(&id);
            // Of the others all but the last are lost on the way.
            for i in 0..others {
                let copies = alice
                    .seal(&format!("{id}, other {i}"), convo, is_group)
                    .await;
                assert_eq!(copies.len(), 2, "{case}");
                if i + 1 == others {
                    alice.post(&copies).await;
                }
                for envelope in &copies {
                    alice.history.outbox_accepted(envelope);
                }
            }
            for device in [&mut bob, &mut laptop] {
                assert_eq!(device.reads().await, (1, 0), "{case}");
            }
            let newer = alice.seal(&id, convo, is_group).await;
            assert_eq!(newer.len(), 2, "{case}");
            for (a, b) in older.iter().zip(&newer) {
                assert_eq!(a.to, b.to);
                assert_ne!(a.ciphertext, b.ciphertext);
                // (To our own device a contact's message goes under an id of the envelope's own.)
                let own = !is_group && a.to != older[0].to;
                assert_eq!(a.msg_id == b.msg_id, !own, "{case}");
            }
            let both = if older_first {
                [&older, &newer]
            } else {
                [&newer, &older]
            };
            for copies in both {
                alice.post(copies).await;
            }
            // And each once more, as after an answer that was lost.
            for copies in both {
                alice.post(copies).await;
            }
            let opens = if others == MANY { (1, 1) } else { (2, 0) };
            for (device, thread) in [(&mut bob, &alices_key), (&mut laptop, &bobs_key)] {
                assert_eq!(device.reads().await, opens, "{case}");
                let thread = if is_group { convo } else { thread.as_str() };
                assert_eq!(device.shows(thread, is_group, &id), 1, "{case}");
            }
            // Taken, both of them.
            for copies in both {
                alice.post(copies).await;
            }
            for device in [&mut bob, &mut laptop] {
                assert_eq!(device.reads().await, (0, 0), "{case}");
            }
        }
    }
}
