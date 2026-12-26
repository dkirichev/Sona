//! What a block takes back of reactions, pins and the timer comes back with the unblock.

use super::*;
use crate::history::{Direction, Setting};

fn account(name: &str) -> Account {
    crypto_core::create_account_with_username(name, "Test-Password-123!")
        .unwrap()
        .0
}

fn key(account: &Account) -> String {
    account.ratchet_ref().identity_key()
}

fn device(id: &str, key: &str) -> RosterDevice {
    RosterDevice {
        device_id: id.into(),
        identity_key: key.into(),
        signing_key: String::new(),
    }
}

/// Alice, and Bob on his phone and a tablet; she has two messages of his.
struct Two {
    client: Client,
    alice: Account,
    history: History,
    phone: Account,
    tablet: Account,
    routes: FanRoutes,
}

fn resolved(devices: Vec<RosterDevice>) -> (ResolvedDevices, RosterUpdate) {
    let primary_key = devices[0].identity_key.clone();
    let update = RosterUpdate::Verified {
        binding_seq: 0,
        seq: 1,
        primary_key: primary_key.clone(),
        devices: devices.clone(),
    };
    let found = ResolvedDevices {
        primary_key,
        roster_seq: Some(1),
        devices,
        proven: Vec::new(),
    };
    (found, update)
}

fn two() -> Two {
    let (mut alice, mut phone, tablet) = (account("alice"), account("bob"), account("bob"));
    let bundle = phone.ratchet().create_bundle();
    alice.ratchet().establish_outbound(&bundle).unwrap();
    let mut history = History::new();
    history.set_self_primary_key(&key(&alice));
    history.pin_contact("bob", &key(&phone), false);
    for id in ["m", "n"] {
        history.record(&key(&phone), Direction::Incoming, id, "hi", 1);
    }
    let bobs = vec![device("0", &key(&phone)), device("ab", &key(&tablet))];
    let me = resolved(vec![device("0", &key(&alice))]);
    let mut routes = FanRoutes::of_group("alice", me, false);
    routes.theirs.push(("bob".into(), resolved(bobs)));
    Two {
        client: Client::new("http://127.0.0.1:9", "ws://127.0.0.1:9/v1/ws", ""),
        alice,
        history,
        phone,
        tablet,
        routes,
    }
}

impl Two {
    fn bob(&self) -> String {
        key(&self.phone)
    }

    /// Said to Bob's phone, and on its way when he is blocked.
    fn says(&mut self, what: Setting) {
        let bob = self.bob();
        let mailbox = crate::identity_hash_for("bob");
        let payload = self.history.as_it_stands(&bob, &what, 1).unwrap();
        let copy = seal_payload_to(&mut self.alice, &mailbox, &bob, &payload, &random_msg_id());
        let copies = vec![copy.unwrap()];
        self.history.outbox_push_setting(&bob, &what, copies);
    }

    fn react(&mut self, id: &str, emoji: &str, add: bool) {
        let bob = self.bob();
        assert!(self.history.react(&bob, id, "", emoji, add));
        self.says(Setting::reaction(id, emoji));
    }

    fn blocks(&mut self, blocked: bool) {
        let set = |c: &mut crate::history::ContactPin| c.blocked = blocked;
        assert!(self.history.with_contact_mut("bob", set));
        if blocked {
            let bob = self.bob();
            let client = &self.client;
            client
                .stop_sending_to(&mut self.history, "bob", &bob)
                .unwrap();
        }
    }

    fn again(&mut self) -> bool {
        let bob = self.bob();
        let (alice, history) = (&mut self.alice, &mut self.history);
        self.client
            .say_again(&self.routes, alice, history, &bob)
            .unwrap()
    }

    /// What waits for Bob's phone, or his tablet, as that opens it; and it is in.
    fn gets(&mut self, tablet: bool) -> Vec<String> {
        let mailbox = match tablet {
            true => self.client.device_mailbox("bob", "ab").unwrap(),
            false => crate::identity_hash_for("bob"),
        };
        let who = match tablet {
            true => &mut self.tablet,
            false => &mut self.phone,
        };
        let mut out = Vec::new();
        for envelope in self.history.outbox_for(&mailbox) {
            self.history.outbox_ack(&envelope);
            let frame = serde_json::json!({ "type": "message", "envelope": envelope });
            let event = match crate::decode_frame(&frame.to_string(), who) {
                crate::Decoded::Event { event, .. } => event,
                other => panic!("{other:?}"),
            };
            out.push(match event {
                InboundEvent::Reaction {
                    target_msg_id,
                    emoji,
                    add,
                    ..
                } => format!("{target_msg_id} {emoji} {add}"),
                InboundEvent::MessagePinned { msg_id, pin, .. } => format!("{msg_id} pin {pin}"),
                InboundEvent::TimerUpdate {
                    disappearing_secs, ..
                } => format!("timer {disappearing_secs:?}"),
                other => panic!("{other:?}"),
            });
        }
        out
    }
}

#[test]
fn what_a_block_took_back_is_told_as_it_stands_when_it_ends() {
    let mut t = two();
    let bob = t.bob();
    t.react("m", "👍", true);
    t.react("m", "🎉", true);
    t.react("m", "🎉", false);
    t.history.set_msg_pinned(&bob, "n", true);
    t.says(Setting::pin("n"));
    t.history.set_timer(&bob, Some(60));
    t.says(Setting::timer());
    t.react("n", "👍", true);
    t.blocks(true);
    assert!(t.gets(false).is_empty(), "it does not go to who is blocked");
    assert!(!t.again() && t.gets(false).is_empty());
    assert!(t.history.taken_back_convos(now()).is_empty());
    // Kept on the disk; one of the messages is gone by the time.
    let kept = serde_json::to_value(&t.history).unwrap();
    t.history = serde_json::from_value(kept).unwrap();
    t.history.delete_message(&bob, "n");
    t.blocks(false);
    assert_eq!(t.history.taken_back_convos(now()), [&*bob]);
    assert!(t.again());
    let all = ["m 🎉 false", "m 👍 true", "timer Some(60)"];
    let mut got = t.gets(false);
    got.sort_unstable();
    assert_eq!(got, all);
    // The tablet has no keys at the relay yet: it is told when it has.
    assert!(t.gets(true).is_empty() && !t.again());
    let bundle = t.tablet.ratchet().create_bundle();
    t.alice.ratchet().establish_outbound(&bundle).unwrap();
    assert!(t.again());
    let mut got = t.gets(true);
    got.sort_unstable();
    assert_eq!(got, all);
    assert!(t.gets(false).is_empty(), "once");
    assert!(t.history.taken_back_convos(now()).is_empty());
}

/// A message that was on its way as well, and is owed to him now, goes before a reaction to it.
#[test]
fn it_goes_behind_the_messages_that_are_owed() {
    let mut t = two();
    let bob = t.bob();
    t.react("m", "👍", true);
    t.blocks(true);
    t.blocks(false);
    t.history.owe(vec![crate::history::Owed {
        msg_id: "ours".into(),
        convo: bob.clone(),
        group: false,
        mailbox: crate::identity_hash_for("bob"),
        key: bob.clone(),
        ours: false,
        since: now(),
    }]);
    assert!(!t.again());
    t.history.forget_owed(&bob);
    assert!(t.again());
    assert_eq!(t.gets(false), ["m 👍 true"]);
}

/// An outbox of an older version says of a reaction only that it is one of his: it opens, and a
/// block takes it back for good, as it did there.
#[test]
fn an_older_outbox_opens() {
    let mut t = two();
    t.react("m", "👍", true);
    let mut kept = serde_json::to_value(&t.history).unwrap();
    let item = kept["outbox"][0].as_object_mut().unwrap();
    assert!(item.remove("setting").is_some());
    t.history = serde_json::from_value(kept).unwrap();
    assert_eq!(t.history.outbox_len(), 1);
    t.blocks(true);
    t.blocks(false);
    assert!(!t.again() && t.history.outbox_is_empty());
}

/// What his tablet missed while it had no keys, and is told late, is on its way when he is blocked:
/// it is told that after the block as well.
#[test]
fn what_a_device_without_keys_is_told_late_is_taken_back_as_well() {
    let mut t = two();
    let bob = t.bob();
    assert!(t.history.react(&bob, "m", "", "👍", true));
    let tablet = (
        t.client.device_mailbox("bob", "ab").unwrap(),
        key(&t.tablet),
    );
    let what = Setting::reaction("m", "👍");
    t.history.leave_untold(&bob, &what, tablet, false);
    let bundle = t.tablet.ratchet().create_bundle();
    t.alice.ratchet().establish_outbound(&bundle).unwrap();
    let late = |t: &mut Two| {
        let (alice, history) = (&mut t.alice, &mut t.history);
        t.client
            .seal_untold(&t.routes, alice, history, &bob)
            .unwrap()
    };
    assert!(late(&mut t) && !late(&mut t));
    t.blocks(true);
    assert!(t.gets(true).is_empty());
    t.blocks(false);
    assert!(t.again());
    assert_eq!(t.gets(true), ["m 👍 true"]);
}
