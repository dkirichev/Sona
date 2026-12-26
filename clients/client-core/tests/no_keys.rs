//! A device that is being linked is in its account's list before it has any keys at the relay — or
//! for good, if the link is given up. It stops nobody: a reaction, a pin and the timer of a chat
//! go to all the others, of the contact's and of our own, and it is told once it has keys.

use client_core::multidevice::{FanRoutes, LinkRequest};
use client_core::{contact_for, Client, Contact, Direction, History, InboundEvent};
use crypto_core::{create_account_with_username, Account};

mod common;
use common::spawn_relay;

const PASSWORD: &str = "Test-Password-123!";

struct Person {
    account: Account,
    history: History,
}

impl Person {
    async fn new(client: &Client, name: &str) -> Self {
        let mut account = create_account_with_username(name, PASSWORD).unwrap().0;
        client.register(&mut account, 10).await.unwrap();
        Self {
            account,
            history: History::new(),
        }
    }

    fn contact(&self) -> Contact {
        let key = self.account.ratchet_ref().identity_key();
        contact_for(self.account.account_id(), &key)
    }

    /// A device of theirs is let in, and has not been heard of since.
    async fn lets_in(&mut self, client: &Client) -> (Account, LinkRequest) {
        let name = self.account.account_id().to_string();
        let device = create_account_with_username(&name, PASSWORD).unwrap().0;
        let request = client.create_link_request(&device);
        client
            .authorize_link(&self.account, &mut self.history, &request, PASSWORD)
            .await
            .unwrap();
        (device, request)
    }
}

/// The same message in both histories, from `from`.
fn said(from: &mut Person, to: &mut Person, id: &str) {
    let (his, hers) = (from.contact().identity_key, to.contact().identity_key);
    from.history
        .record(&hers, Direction::Outgoing, id, "hi", 1000);
    to.history.record(&his, Direction::Incoming, id, "hi", 1000);
}

/// Everything a device missed is sealed for it, now that there are keys.
async fn catch_up(client: &Client, me: &mut Person, with: &Contact) {
    let my_name = me.account.account_id().to_string();
    let routes: FanRoutes = client
        .fetch_fan_routes_fresh(&with.username, &my_name)
        .await
        .unwrap();
    let missing = routes.missing(client, &me.account, &me.history.self_device_id());
    let keys = client.fetch_device_bundles(&missing).await;
    client.install_device_sessions(&mut me.account, &keys);
    let convo = &with.identity_key;
    assert!(client
        .seal_untold(&routes, &mut me.account, &mut me.history, convo)
        .unwrap());
}

#[tokio::test]
async fn a_device_without_keys_stops_nobody_and_is_told_later() {
    let (base, ws, _relay) = spawn_relay().await;
    let pinned = Client::fetch_kt_pubkey(&base, None).await.unwrap();
    let client = Client::new(&base, &ws, &pinned);
    let mut alice = Person::new(&client, "alice").await;
    let mut bob = Person::new(&client, "bob").await;
    said(&mut alice, &mut bob, "m");
    let (mut hers, her_request) = alice.lets_in(&client).await;
    let (_his, his_request) = bob.lets_in(&client).await;

    // Bob reacts, takes that back and reacts again, pins the message and sets the timer.
    let to_her = alice.contact();
    let (account, history) = (&mut bob.account, &mut bob.history);
    let mut went = Vec::new();
    for add in [true, false, true] {
        history.react(&to_her.identity_key, "m", "", "👍", add);
        let (id, emoji) = ("m".to_string(), "👍".to_string());
        let fan = client.prepare_reaction_fanout(account, history, &to_her, id, emoji, add);
        went.push(fan.await.unwrap());
    }
    history.set_msg_pinned(&to_her.identity_key, "m", true);
    let fan = client.prepare_pin_fanout(account, history, &to_her, "m".into(), true);
    went.push(fan.await.unwrap());
    history.set_timer(&to_her.identity_key, Some(60));
    let fan = client.prepare_timer_fanout(account, history, &to_her, Some(60));
    went.push(fan.await.unwrap());
    for fan in &went {
        assert_eq!((fan.immediate.len(), fan.deferred.len()), (1, 0));
        client.post_envelopes(&fan.immediate).await.unwrap();
    }
    let inbox = client.fetch_inbox(&mut alice.account).await.unwrap();
    assert_eq!(inbox.len(), 5, "her phone has it all");
    // (That is written down.)
    let kept = serde_json::to_string(&bob.history).unwrap();
    bob.history = serde_json::from_str(&kept).unwrap();
    let her_laptop = hers.ratchet_ref().identity_key();
    assert!(bob.history.owes(&her_laptop));

    // Her laptop is ready: it hears how each of the three stands, once.
    client
        .complete_link(&mut hers, &her_request, PASSWORD)
        .await
        .unwrap();
    catch_up(&client, &mut bob, &to_her).await;
    let mailbox = client
        .device_mailbox("alice", &her_request.device_id)
        .unwrap();
    let sealed = bob.history.outbox_for(&mailbox);
    // (One after the other, as the outbox does: they are for one mailbox.)
    for one in &sealed {
        client
            .post_envelopes(std::slice::from_ref(one))
            .await
            .unwrap();
    }
    let inbox = client.fetch_inbox_as(&mut hers, &mailbox).await.unwrap();
    let [InboundEvent::Reaction { add: true, .. }, InboundEvent::MessagePinned { pin: true, .. }, InboundEvent::TimerUpdate {
        disappearing_secs: Some(60),
        ..
    }] = &inbox[..]
    else {
        panic!("{inbox:?}");
    };
    assert!(!bob.history.owes(&her_laptop));
    // His own second device has no keys yet, and is still to be told.
    let his = client.device_mailbox("bob", &his_request.device_id);
    assert_eq!(bob.history.owed_at(&his.unwrap()).len(), 1);

    // Revoked, it is not.
    let device = his_request.device_id.clone();
    client
        .revoke_device(&bob.account, &mut bob.history, &device)
        .await
        .unwrap();
    catch_up(&client, &mut bob, &to_her).await;
    assert!(bob.history.owed_convos(0).is_empty());
}
