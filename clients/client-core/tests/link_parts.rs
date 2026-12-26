//! Linking a device against a real relay, step by step as a shell takes them: the chats in parts,
//! what goes wrong half way, and a device or a relay of an older version on the other side.

use client_core::history::handover::HandingState;
use client_core::multidevice::{LinkRequest, Next};
use client_core::{Client, ClientError, Direction, History, InboundEvent};
use crypto_core::{create_account_with_username, Account};

mod common;
use common::spawn_relay;

const PASSWORD: &str = "Alice-Password-123!";

fn now() -> u64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    since.unwrap().as_secs()
}

/// Alice with one device and `n` messages in a chat with Bob, who has one too.
struct World {
    client: Client,
    alice: Account,
    ours: History,
    bob: Account,
    bobs: History,
    bob_key: String,
}

async fn world(n: usize) -> World {
    let (base, ws, _state) = spawn_relay().await;
    let pinned = Client::fetch_kt_pubkey(&base, None).await.unwrap();
    let client = Client::new(&base, &ws, &pinned);
    let (mut alice, _) = create_account_with_username("alice", PASSWORD).unwrap();
    let (mut bob, _) = create_account_with_username("bob", "Bob-Password-456!").unwrap();
    client.register(&mut alice, 10).await.unwrap();
    client.register(&mut bob, 10).await.unwrap();
    let bob_key = bob.ratchet_ref().identity_key();
    let mut ours = History::new();
    ours.set_self_keys(
        &alice.ratchet_ref().identity_key(),
        &alice.ratchet_ref().signing_key(),
    );
    ours.pin_contact("bob", &bob_key, true);
    for i in 0..n {
        let way = [Direction::Incoming, Direction::Outgoing][i % 2];
        let at = now() - 1_000_000 + i as u64;
        ours.record(&bob_key, way, &format!("m{i}"), &format!("text {i}"), at);
    }
    World {
        client,
        alice,
        ours,
        bob,
        bobs: History::new(),
        bob_key,
    }
}

impl World {
    fn new_device(&self) -> (Account, LinkRequest) {
        let (device, _) = create_account_with_username("alice", PASSWORD).unwrap();
        let req = self.client.create_link_request(&device);
        (device, req)
    }

    /// What a shell does when "approve" is pressed; the chats go out separately.
    async fn approve(&mut self, req: &LinkRequest) {
        let enrolled = self
            .client
            .enroll_device(&self.alice, &mut self.ours, req)
            .await;
        enrolled.unwrap();
        let started = self.ours.start_handover(&self.alice, req, PASSWORD);
        started.unwrap();
    }

    /// The parts that are due now go out.
    async fn hand_over(&mut self, now: u64) {
        self.client.hand_over(&mut self.ours, now).await.unwrap();
    }

    /// Whatever came for the primary.
    async fn receive(&mut self) -> Vec<InboundEvent> {
        let got = self.client.fetch_inbox(&mut self.alice).await.unwrap();
        got.iter().for_each(|event| self.ours.apply(event));
        got
    }
}

fn ids(h: &History, peer: &str) -> Vec<String> {
    let all = h.messages(peer).iter();
    all.map(|m| m.msg_id.clone()).collect()
}

/// Every part that is there.
async fn take_all(client: &Client, h: &mut History) -> usize {
    let mut n = 0;
    while let Next::Part(part) = client.next_part(h, 0).await.unwrap() {
        assert!(
            h.takes(),
            "a shell looks for parts only while there are some"
        );
        assert!(h.take_part(*part, now()));
        n += 1;
    }
    n
}

#[tokio::test]
async fn twenty_thousand_messages_arrive_and_the_newest_can_be_read_after_one_part() {
    let mut w = world(20_000).await;
    let (device, req) = w.new_device();
    assert!(w.client.find_link(&req).await.unwrap().is_none(), "not yet");
    w.approve(&req).await;
    let key = &req.record.identity_key;
    assert_eq!(w.ours.handing_to(key), Some(HandingState::Sending));
    w.hand_over(now()).await;
    assert_eq!(w.ours.handing_to(key), Some(HandingState::Waiting));

    let found = w.client.find_link(&req).await.unwrap().expect("approved");
    let wrong = w
        .client
        .open_link(&device, &req, &found, "Not-The-Password-1!");
    assert!(matches!(wrong.await, Err(ClientError::WrongPassword)));
    let linked = w.client.open_link(&device, &req, &found, PASSWORD).await;
    let mut theirs = linked.unwrap().history;
    // This is what the person sees first.
    assert_eq!(theirs.last_message(&w.bob_key).unwrap().body, "text 19999");
    assert_eq!(theirs.messages(&w.bob_key).len(), 40);
    assert!(theirs.contact_verified("bob"));
    assert!(theirs.is_own_device(&w.alice.ratchet_ref().identity_key()));
    assert!(theirs.takes() && !theirs.is_primary_device());
    let more = take_all(&w.client, &mut theirs).await;
    assert!(more >= 1);
    assert_eq!(ids(&theirs, &w.bob_key), ids(&w.ours, &w.bob_key));
}

/// Bob wrote before he knew of the new device, and his message reaches Alice's primary after the
/// chats were exported and before the new device was heard from: only the primary has it, and has
/// nobody to pass it on to yet.
#[tokio::test]
async fn a_message_that_only_the_primary_got_during_the_linking_reaches_the_new_device() {
    let mut w = world(10).await;
    let alice = w.client.add_contact(&mut w.bob, "alice").await.unwrap();
    let before = w
        .client
        .prepare_text_fanout(&mut w.bob, &mut w.bobs, &alice, "on my way", None, false)
        .await
        .unwrap();
    assert_eq!(before.immediate.len(), 1, "sealed for one device");

    let (mut device, req) = w.new_device();
    w.approve(&req).await;
    w.hand_over(now()).await;
    let found = w.client.find_link(&req).await.unwrap().unwrap();
    let linked = w.client.open_link(&device, &req, &found, PASSWORD).await;
    let mut theirs = linked.unwrap().history;
    w.client.post_envelopes(&before.immediate).await.unwrap();
    assert_eq!(w.receive().await.len(), 1);

    let primary = w.alice.ratchet_ref().identity_key();
    let bundle = w.client.primary_bundle("alice", &primary).await.unwrap();
    let hello = w.client.greeting(&mut device, &mut theirs, Some(&bundle));
    w.client.post_envelopes(&[hello.unwrap()]).await.unwrap();
    let said = w.receive().await;
    let from = said[0].sender_identity_key();
    assert!(w.ours.heard_from_linked(from, now()));
    take_all(&w.client, &mut theirs).await;
    let has = |h: &History| ids(h, &w.bob_key).contains(&before.msg_id);
    assert!(!has(&theirs));
    // A minute later.
    w.client.hand_over(&mut w.ours, now() + 61).await.unwrap();
    assert_eq!(take_all(&w.client, &mut theirs).await, 1);
    assert!(has(&theirs));
    assert_eq!(ids(&theirs, &w.bob_key), ids(&w.ours, &w.bob_key));
    assert!(!theirs.taking().unwrap().waits());
}

#[tokio::test]
async fn an_approval_that_did_not_get_through_is_given_again_and_the_device_is_listed_once() {
    let mut w = world(3).await;
    let (device, req) = w.new_device();
    // Listed, and then the primary was closed before anything of it was on its disk.
    let mut lost = w.ours.clone();
    let first = w.client.enroll_device(&w.alice, &mut lost, &req).await;
    assert_eq!(first.unwrap(), 0);
    // The person makes a new code on the new device, or shows the old one again.
    let again = w.client.renew_link_request(&req);
    assert_eq!(again.device_id, req.device_id);
    assert_ne!(again.provisioning_id, req.provisioning_id);
    w.approve(&again).await;
    w.hand_over(now()).await;
    let roster = w.client.fetch_verified_roster("alice").await.unwrap();
    assert_eq!(roster.unwrap().devices.len(), 2);
    let found = w.client.find_link(&again).await.unwrap().unwrap();
    let linked = w.client.open_link(&device, &again, &found, PASSWORD).await;
    assert_eq!(linked.unwrap().history.messages(&w.bob_key).len(), 3);
    // The same id with other keys is not the same device.
    let (_, mut other) = w.new_device();
    other.device_id = req.device_id.clone();
    let refused = w.client.enroll_device(&w.alice, &mut w.ours, &other).await;
    assert!(refused.is_err());
}

#[tokio::test]
async fn a_linked_device_gets_its_chats_again_without_a_password() {
    let mut w = world(50).await;
    let (mut device, req) = w.new_device();
    w.approve(&req).await;
    w.hand_over(now()).await;
    let mut theirs = w
        .client
        .complete_link(&mut device, &req, PASSWORD)
        .await
        .unwrap()
        .history;
    w.receive().await;
    theirs.delete_message(&w.bob_key, "m8");
    let mut without = History::new();
    without.set_self_device(&req.device_id, false);
    without.set_self_primary_key(&w.alice.ratchet_ref().identity_key());

    // From a device that has the key it got when it was linked.
    let asked = w.client.asking(&mut device, &mut theirs, None, None, None);
    w.client.post_envelopes(&[asked.unwrap()]).await.unwrap();
    let events = w.receive().await;
    let [InboundEvent::HandoverAsked {
        sender_identity_key: from,
        link_secret_b64: key,
        shown,
        since,
        ..
    }] = &events[..]
    else {
        panic!("{events:?}");
    };
    assert!(w.ours.grant_handover(from, key, shown, *since));
    w.client.hand_over(&mut w.ours, now()).await.unwrap();
    assert_eq!(take_all(&w.client, &mut theirs).await, 1);
    assert_eq!(theirs.messages(&w.bob_key).len(), 49, "m8 stays deleted");

    // From one that has not: the password is asked for on the primary, and opens it there.
    let asked = w.client.asking(&mut device, &mut without, None, None, None);
    w.client.post_envelopes(&[asked.unwrap()]).await.unwrap();
    let events = w.receive().await;
    let [InboundEvent::HandoverAsked {
        sender_identity_key: from,
        provisioning_id: id,
        link_secret_b64: key,
        shown,
        since,
    }] = &events[..]
    else {
        panic!("{events:?}");
    };
    assert!(!w.ours.grant_handover(from, key, shown, *since));
    let looked = w.client.next_part(&without, 0).await.unwrap();
    assert!(matches!(looked, Next::Nothing));
    w.ours.answer_handover(from, id, key, PASSWORD).unwrap();
    w.client.hand_over(&mut w.ours, now()).await.unwrap();
    let looked = w.client.next_part(&without, 0).await.unwrap();
    assert!(matches!(looked, Next::Password));
    let wrong = w.client.open_asked(&mut without, "Not-The-Password-1!");
    assert!(matches!(wrong.await, Err(ClientError::WrongPassword)));
    let all = w.client.open_asked(&mut without, PASSWORD).await.unwrap();
    assert!(!all, "the parts follow");
    take_all(&w.client, &mut without).await;
    assert_eq!(without.messages(&w.bob_key).len(), 50);

    // It has the key now. Back after a long time it asks for what is new since then.
    let bob = w.bob_key.clone();
    w.ours
        .record(&bob, Direction::Incoming, "late", "late", now());
    let since = Some(now() - 60);
    let asked = w
        .client
        .asking(&mut device, &mut without, None, None, since);
    w.client.post_envelopes(&[asked.unwrap()]).await.unwrap();
    assert!(!without.taking().unwrap().whole_waits());
    let events = w.receive().await;
    let [InboundEvent::HandoverAsked {
        sender_identity_key: from,
        link_secret_b64: key,
        shown,
        since: Some(since),
        ..
    }] = &events[..]
    else {
        panic!("{events:?}");
    };
    assert!(w.ours.grant_handover(from, key, shown, Some(*since)));
    w.client.hand_over(&mut w.ours, now()).await.unwrap();
    assert_eq!(take_all(&w.client, &mut without).await, 1);
    assert_eq!(without.messages(&bob).last().unwrap().msg_id, "late");
    assert!(!without.taking().unwrap().waits());
}

/// 0.1.75 on the new device: its code does not speak of parts, and it gets one piece. On the
/// primary: what this device finds is one piece, and it says hello all the same.
#[tokio::test]
async fn with_an_older_version_on_either_side_the_chats_go_in_one_piece() {
    let mut w = world(30).await;
    let (mut device, req) = w.new_device();
    let mut old: serde_json::Value = serde_json::to_value(&req).unwrap();
    assert_eq!(old["parts"], 1);
    old.as_object_mut().unwrap().remove("parts");
    let old: LinkRequest = serde_json::from_value(old).unwrap();
    assert!(!old.takes_parts());
    let seq = w
        .client
        .authorize_link(&w.alice, &mut w.ours, &old, PASSWORD)
        .await;
    assert_eq!(seq.unwrap(), 0);
    assert_eq!(w.ours.handover_due(), None);
    let linked = w.client.complete_link(&mut device, &old, PASSWORD).await;
    let linked = linked.unwrap();
    assert!(linked.history_synced);
    assert_eq!(linked.history.messages(&w.bob_key).len(), 30);
    let taking = linked.history.taking().unwrap();
    assert!(taking.greeted && !taking.waits());
    let said = w.receive().await;
    assert!(matches!(said[..], [InboundEvent::SelfReadSeen { .. }]));
}

/// The new device left its first keys with the code. From the moment it is listed, everybody can
/// write to it, and the primary passes on what only it is sent: all of it waits there when the
/// device finishes.
#[tokio::test]
async fn a_device_that_is_listed_can_be_written_to_before_it_did_anything() {
    let mut w = world(3).await;
    let alice = w.client.add_contact(&mut w.bob, "alice").await.unwrap();
    // Sealed before Bob could know of the new device.
    let before = w
        .client
        .prepare_text_fanout(&mut w.bob, &mut w.bobs, &alice, "on my way", None, false)
        .await
        .unwrap();
    let (mut device, req) = w.new_device();
    let keys = w.client.first_keys(&mut device, &req).unwrap();
    let put = w.client.put_piece(&keys.id, keys.bytes()).await;
    put.unwrap();

    let hash = w.alice.identity_hash().as_str().to_string();
    let listed = w.client.listed(&hash, Some(&req)).await.unwrap();
    let mut next = w
        .client
        .with_device(&w.alice, &w.ours, listed, &req)
        .unwrap();
    w.client.publish_list(&mut next).await.unwrap();
    assert!(next.keys.is_none(), "on the relay");
    w.client.adopt_list(&w.alice, &mut w.ours, &next);
    let bundle = next.bundle.unwrap();
    assert!(Client::know_linked(&mut w.alice, &w.ours, &bundle));
    let started = w.ours.start_handover(&w.alice, &req, PASSWORD);
    started.unwrap();
    w.hand_over(now()).await;

    w.client.post_envelopes(&before.immediate).await.unwrap();
    for event in w.receive().await {
        let passed = w.client.forward_inbound(&mut w.alice, &mut w.ours, &event);
        assert!(passed.unwrap());
    }
    let passed = w.ours.outbox_due(now());
    w.client.post_envelopes(&passed).await.unwrap();
    // One that Bob writes now goes to it directly.
    let after = w
        .client
        .prepare_text_fanout(&mut w.bob, &mut w.bobs, &alice, "here", None, false)
        .await
        .unwrap();
    assert_eq!(after.immediate.len(), 2);
    w.client.post_envelopes(&after.immediate).await.unwrap();

    let found = w.client.find_link(&req).await.unwrap().unwrap();
    let linked = w.client.open_link(&device, &req, &found, PASSWORD).await;
    let mut theirs = linked.unwrap().history;
    let mailbox = w.client.device_mailbox("alice", &req.device_id).unwrap();
    let waited = w.client.fetch_inbox_as(&mut device, &mailbox).await;
    waited.unwrap().iter().for_each(|event| theirs.apply(event));
    let texts: Vec<_> = theirs
        .messages(&w.bob_key)
        .iter()
        .map(|m| &m.body)
        .collect();
    assert!(texts.iter().any(|t| *t == "on my way"), "{texts:?}");
    assert!(texts.iter().any(|t| *t == "here"), "{texts:?}");

    // Asked to put them there again (the answer was lost), the primary leaves them alone.
    let again = w.client.listed(&hash, Some(&req)).await.unwrap();
    let mut again = w
        .client
        .with_device(&w.alice, &w.ours, again, &req)
        .unwrap();
    w.client.publish_list(&mut again).await.unwrap();
    assert!(again.keys.is_none());
    let two = again.bundle.unwrap();
    assert_ne!(two.one_time_key, bundle.one_time_key);
}

/// Approved, and nobody ever opened it: it does not stay in the list for good. One that said a
/// word does, however long it is silent after that.
#[tokio::test]
async fn a_device_that_was_never_finished_is_given_up_after_a_week() {
    let mut w = world(1).await;
    let (_, req) = w.new_device();
    w.approve(&req).await;
    let week = 7 * 86_400;
    assert!(w.ours.never_opened(now() + week - 60).is_empty());
    let gone = w.ours.never_opened(now() + week);
    assert_eq!(gone, [(req.device_id.clone(), false)]);
    let unused = w
        .client
        .was_never_opened("alice", &req.device_id, false)
        .await;
    assert!(unused.unwrap());
    // An older one, which nobody can write to until it is finished: after a day.
    let (_, old) = w.new_device();
    let old = LinkRequest { parts: 0, ..old };
    let enrolled = w.client.enroll_device(&w.alice, &mut w.ours, &old).await;
    enrolled.unwrap();
    w.ours.expect_linked(&old.record.identity_key, now());
    assert!(w.ours.never_opened(now() + 86_000).is_empty());
    let gone = w.ours.never_opened(now() + 86_400);
    assert_eq!(gone, [(old.device_id.clone(), true)]);
    let unused = w
        .client
        .was_never_opened("alice", &old.device_id, true)
        .await;
    assert!(unused.unwrap());

    assert!(w.ours.heard_from_linked(&req.record.identity_key, now()));
    // (Approved a second time, by a finger that pressed twice.)
    w.approve(&req).await;
    let revoked = w
        .client
        .revoke_device(&w.alice, &mut w.ours, &old.device_id);
    revoked.await.unwrap();
    assert!(w.ours.never_opened(now() + 400 * 86_400).is_empty());
}

/// The first word of a device that is in use need not have got to the primary: the relay keeps it for
/// a month, and the primary may have been off for longer. That it was opened can be seen all the
/// same.
#[tokio::test]
async fn a_device_in_use_that_the_primary_never_heard_from_stays() {
    let mut w = world(1).await;
    let (mut device, req) = w.new_device();
    w.approve(&req).await;
    w.hand_over(now()).await;
    let opened = w.client.complete_link(&mut device, &req, PASSWORD).await;
    opened.unwrap();
    let judged = w.ours.never_opened(now() + 40 * 86_400);
    assert_eq!(judged, [(req.device_id.clone(), false)]);
    let unused = w.client.was_never_opened("alice", &req.device_id, false);
    assert!(!unused.await.unwrap());
}

fn answer(from: &str) -> InboundEvent {
    let news = client_core::history::OwnNews {
        answer: true,
        ..Default::default()
    };
    InboundEvent::SelfNews {
        sender_identity_key: from.into(),
        news,
    }
}

/// `env` as whoever it is for opens it: (from, key, shown, since) of the request in it.
fn request(env: &protocol_types::Envelope, to: &mut Account) -> (String, String, String, u64) {
    let frame = serde_json::json!({ "type": "message", "envelope": env }).to_string();
    match client_core::decode_frame(&frame, to) {
        client_core::Decoded::Event {
            event:
                InboundEvent::HandoverAsked {
                    sender_identity_key: from,
                    link_secret_b64: key,
                    shown,
                    since: Some(since),
                    ..
                },
            ..
        } => (from, key, shown, since),
        other => panic!("{other:?}"),
    }
}

/// The primary was away for longer than anything is kept for it. A linked device answers, is asked,
/// and gives it what it missed; and one that was linked without a key gets the same from the primary.
#[tokio::test]
async fn whoever_was_away_too_long_gets_what_it_missed_from_the_one_that_answers() {
    let mut w = world(50).await;
    let (mut device, req) = w.new_device();
    w.approve(&req).await;
    w.hand_over(now()).await;
    let linked = w.client.complete_link(&mut device, &req, PASSWORD).await;
    let mut theirs = linked.unwrap().history;
    let hello = w.client.greeting(&mut device, &mut theirs, None);
    let hello = match hello {
        Ok(hello) => hello,
        Err(_) => {
            let me = w.alice.ratchet_ref().identity_key();
            let bundle = w.client.primary_bundle("alice", &me).await.unwrap();
            let hello = w.client.greeting(&mut device, &mut theirs, Some(&bundle));
            hello.unwrap()
        }
    };
    w.client.post_envelopes(&[hello]).await.unwrap();
    w.receive().await;
    let (phone, tablet) = (
        w.alice.ratchet_ref().identity_key(),
        device.ratchet_ref().identity_key(),
    );
    let (bob, since) = (w.bob_key.clone(), now() - 3_600);

    theirs.record(&bob, Direction::Incoming, "missed", "missed", now() - 60);
    w.ours.apply(&answer(&tablet));
    assert!(w.ours.whom_to_ask().is_none(), "nothing was missed");
    w.ours.note_missed(since);
    assert!(w.ours.whom_to_ask().is_none(), "nobody has answered");
    w.ours.apply(&answer(&tablet));
    let (of, since) = w.ours.whom_to_ask().expect("the tablet can be asked");
    assert_eq!(of, tablet);
    let asked = (w.client).asking(&mut w.alice, &mut w.ours, None, Some(&of), Some(since));
    let (from, key, shown, since) = request(&asked.unwrap(), &mut device);
    assert_eq!(from, phone);
    assert!(
        !theirs.grant_handover(&from, &key, &shown, None),
        "a linked device does not give everything"
    );
    assert!(theirs.grant_handover(&from, &key, &shown, Some(since)));
    theirs.hand_only_to_ours();
    w.client.hand_over(&mut theirs, now()).await.unwrap();
    assert!(w.ours.takes());
    assert_eq!(take_all(&w.client, &mut w.ours).await, 1);
    assert_eq!(w.ours.messages(&bob).last().unwrap().msg_id, "missed");
    assert!(!w.ours.takes() && w.ours.is_primary_device());

    // The tablet as if a version had linked it that gave out no keys.
    let mut old = serde_json::to_value(&theirs).unwrap();
    old.as_object_mut().unwrap().remove("taking");
    let mut theirs: History = serde_json::from_value(old).unwrap();
    w.ours.hand_nothing_to(&tablet);
    w.ours.pin_contact("eve", "eve-key", false);
    w.ours
        .record(&bob, Direction::Incoming, "before", "before", now() - 900);
    let unknown = w.ours.clone().grant_handover(&tablet, "k", "", Some(0));
    assert!(!unknown, "nobody knows since when it is there");
    w.ours.know_linked(now() - 600);
    w.ours.note_missed(now() - 3_600);
    w.ours.apply(&answer(&tablet));
    assert!(w.ours.whom_to_ask().is_none(), "it never had the password");
    w.ours
        .record(&bob, Direction::Incoming, "later", "later", now() - 30);
    theirs.note_missed(now() - 3_600);
    theirs.apply(&answer("somebody"));
    assert!(theirs.whom_to_ask().is_none());
    theirs.apply(&answer(&phone));
    let (of, since) = theirs.whom_to_ask().expect("the primary can be asked");
    let asked = (w.client).asking(&mut device, &mut theirs, None, Some(&of), Some(since));
    let (from, key, shown, since) = request(&asked.unwrap(), &mut w.alice);
    assert!(
        !w.ours.grant_handover(&from, &key, &shown, None),
        "all of it takes the password"
    );
    assert!(!w.ours.grant_handover("somebody", &key, &shown, Some(since)));
    assert!(w.ours.grant_handover(&from, &key, &shown, Some(since)));
    w.client.hand_over(&mut w.ours, now()).await.unwrap();
    assert_eq!(take_all(&w.client, &mut theirs).await, 1);
    assert_eq!(theirs.messages(&bob).last().unwrap().msg_id, "later");
    let had: Vec<_> = ids(&theirs, &bob);
    assert!(!had.contains(&"before".into()), "from before it was known");
    assert!(theirs.contact_pins().all(|(name, _)| name != "eve"));
    // What it got does not show that it knows the password, however it asks.
    let asked = (w.client).asking(&mut device, &mut theirs, None, None, Some(0));
    let (from, key, shown, _) = request(&asked.unwrap(), &mut w.alice);
    let mut asked_all = w.ours.clone();
    assert!(!asked_all.grant_handover(&from, &key, &shown, None));
    assert!(w.ours.grant_handover(&from, &key, &shown, Some(0)));
    w.client.hand_over(&mut w.ours, now()).await.unwrap();
    take_all(&w.client, &mut theirs).await;
    assert_eq!(ids(&theirs, &bob), had);
}

/// A device that was approved here and did not open its chats, for want of the password, gets none
/// by saying that it missed some.
#[tokio::test]
async fn an_approved_device_without_the_password_gets_nothing_by_asking_for_what_is_new() {
    let mut w = world(50).await;
    let (_device, req) = w.new_device();
    w.approve(&req).await;
    w.hand_over(now()).await;
    let device = req.record.identity_key.clone();
    let gets_nothing_old = |mut ours: History| {
        let mut run = ours.begin_handover(now()).expect("a run");
        let part = run.next_part(&|_| None).expect("a part");
        let part = serde_json::to_string(&part).unwrap();
        assert!(!part.contains("text 49") && !part.contains("bob"), "{part}");
    };
    for shown in ["", "k"] {
        let mut ours = w.ours.clone();
        ours.know_linked(now());
        assert!(!ours.grant_handover(&device, "k", shown, None));
        // (Its request before this one may have been lost.) And that shows nothing for later.
        assert!(ours.grant_handover(&device, "k", shown, Some(0)));
        assert!(!ours.grant_handover(&device, "k", shown, None));
        gets_nothing_old(ours);
    }
    // Nor does one of an older version, which was given no key.
    w.ours.expect_linked(&device, now() + 60);
    assert!(!w.ours.grant_handover(&device, "k", "", None));
    assert!(w.ours.grant_handover(&device, "k", "", Some(0)));
    let mut run = w.ours.begin_handover(now()).expect("a run");
    let part = run.next_part(&|_| None).expect("a part");
    let part = serde_json::to_string(&part).unwrap();
    assert!(!part.contains("text 49") && !part.contains("bob"), "{part}");
}
