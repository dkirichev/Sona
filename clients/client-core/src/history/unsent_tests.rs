//! What a message that is not out yet is, at rest and on its way (`history::unsent`).

use super::*;
use protocol_types::Envelope;

const BOB: &str = "bob-key";

pub(super) fn env(mailbox: u8, id: &str) -> Envelope {
    Envelope {
        to: protocol_types::IdentityHash::from_hex(&format!("{mailbox:02x}").repeat(32)).unwrap(),
        ciphertext: "sealed".into(),
        kind: protocol_types::PayloadKind::Message,
        msg_id: id.into(),
        expires_at: None,
        wake: protocol_types::WakeClass::None,
        raw_identifier: None,
    }
}

fn mailbox(byte: u8) -> String {
    format!("{byte:02x}").repeat(32)
}

fn typed(id: &str, convo: &str) -> Unsent {
    Unsent {
        msg_id: id.into(),
        convo: convo.into(),
        username: "bob".into(),
        group: false,
        body: format!("text {id}"),
        reply: None,
        attachment: None,
        forwarded: false,
        sticker: None,
        picture: None,
        typed_at: 100,
        sealed: None,
        not_for: Vec::new(),
        epoch: None,
        failed: None,
        posts: Posts::default(),
    }
}

/// `id` sealed at `at` for Bob's devices `theirs`, with one copy for our own device 0xee.
fn copies(id: &str, at: u64, expire_secs: u64, theirs: &[u8]) -> SealedCopies {
    SealedCopies {
        sent_at: at,
        expire_secs,
        after: None,
        theirs: theirs
            .iter()
            .map(|b| (env(*b, id), format!("key-{b}")))
            .collect(),
        ours: vec![env(0xee, &format!("own-{id}"))],
        owed: Vec::new(),
    }
}

fn with(ids: &[&str]) -> History {
    let mut h = History::new();
    for id in ids {
        h.queue_unsent(typed(id, BOB));
    }
    h
}

fn queued(h: &History) -> Vec<(String, String)> {
    h.outbox_due(u64::MAX)
        .iter()
        .map(|e| (e.to.as_str()[..2].to_string(), e.msg_id.clone()))
        .collect()
}

fn bodies(h: &History) -> Vec<&str> {
    h.messages(BOB).iter().map(|m| m.body.as_str()).collect()
}

fn reopened(h: &History) -> History {
    let key = [7u8; 32];
    History::open(&key, &h.seal(&key))
}

#[test]
fn a_typed_message_survives_a_restart_and_is_in_no_thread_yet() {
    let h = reopened(&with(&["a", "b"]));
    let waiting: Vec<_> = h.unsealed(BOB).map(|m| m.msg_id.as_str()).collect();
    assert_eq!(waiting, ["a", "b"], "in the order typed");
    assert!(h.messages(BOB).is_empty());
    assert!(h.outbox_is_empty(), "nothing is sealed yet");
    assert_eq!(h.unsent_convos(), vec![(BOB.to_string(), false)]);
}

#[test]
fn a_sealed_message_is_in_its_thread_and_out_once_every_device_has_a_copy() {
    let mut h = with(&["a"]);
    assert_eq!(
        h.seal_unsent("a", "", copies("a", 200, 0, &[1, 2]), 208),
        None
    );
    h.seal_unsent("a", "", copies("a", 201, 0, &[1, 2]), 208); // sealed once
    assert_eq!(h.outbox_len(), 3);
    let mut h = reopened(&h);
    assert_eq!(bodies(&h), ["text a"]);
    assert_eq!(h.messages(BOB)[0].sent_at, 200, "its time is when it went");
    assert!(h.unsealed(BOB).next().is_none());
    assert_eq!(h.outbox_accepted(&env(1, "a")), None, "one device to go");
    assert!(h.unsent_by_id("a").is_some());
    assert!(matches!(
        h.outbox_accepted(&env(2, "a")),
        Some(Settled::Out(m)) if m.msg_id == "a"
    ));
    assert!(h.unsent().is_empty());
    assert_eq!(
        queued(&h),
        [("ee".to_string(), "own-a".to_string())],
        "our own device's copy is not what a message waits for"
    );
}

/// What a build that does not know the list sees and does: it parses the history, has every
/// sealed message in its thread and its envelopes in the outbox, and none that is only typed;
/// and what it writes back opens here.
#[test]
fn an_older_build_keeps_the_history_and_sends_what_is_sealed() {
    /// The parts of the previous release's history that matter here, field for field.
    #[derive(Serialize, Deserialize)]
    struct Item {
        envelope: Envelope,
        due_at: u64,
    }
    #[derive(Serialize, Deserialize)]
    struct Before {
        conversations: HashMap<String, Conversation>,
        #[serde(default)]
        outbox: Vec<Item>,
    }
    let mut h = with(&["a", "b"]);
    h.seal_unsent("a", "", copies("a", 200, 0, &[1]), 208);
    let json = serde_json::to_vec(&h).unwrap();
    let old: Before = serde_json::from_slice(&json).expect("the previous release opens it");
    assert_eq!(old.conversations[BOB].messages.len(), 1);
    assert_eq!(
        old.conversations[BOB].messages[0].status,
        DeliveryStatus::Sent
    );
    assert_eq!(old.outbox.len(), 2);
    let back: History = serde_json::from_slice(&serde_json::to_vec(&old).unwrap()).unwrap();
    assert!(back.unsent().is_empty());
    assert_eq!(bodies(&back), ["text a"]);
}

/// A history with nothing of this kind is written as it always was.
#[test]
fn a_history_without_unsent_messages_is_written_as_before() {
    let mut h = History::new();
    h.record(BOB, Direction::Outgoing, "m", "hi", 5);
    let v: serde_json::Value = serde_json::from_slice(&serde_json::to_vec(&h).unwrap()).unwrap();
    assert!(v.get("unsent").is_none());
    assert!(v.get("early_receipts").is_none());
}

#[test]
fn a_deleted_message_leaves_nothing_to_post() {
    let mut h = with(&["a", "b", "c"]);
    h.seal_unsent("a", "", copies("a", 200, 0, &[1, 2]), 208);
    h.seal_unsent("b", "", copies("b", 201, 0, &[1, 2]), 208);
    h.outbox_accepted(&env(1, "a"));
    h.delete_message(BOB, "a"); // half out
    h.delete_message(BOB, "c"); // only typed
    assert_eq!(bodies(&h), ["text b"]);
    assert_eq!(h.unsent().len(), 1);
    assert!(queued(&h).iter().all(|(_, id)| id.ends_with('b')));
    // …and with the conversation, everything of it.
    h.delete_conversation(BOB);
    assert!(h.unsent().is_empty() && h.outbox_is_empty());
}

#[test]
fn deleting_for_everyone_knows_whether_anyone_may_have_it() {
    let mut h = with(&["a", "b"]);
    h.seal_unsent("a", "", copies("a", 200, 0, &[1]), 208);
    assert_eq!(h.cancel_unsent("a"), Some(true));
    assert_eq!(h.cancel_unsent("b"), Some(false));
    assert_eq!(h.cancel_unsent("gone"), None);
}

#[test]
fn a_failure_takes_back_what_got_in_nowhere_and_keeps_what_did() {
    let mut h = with(&["a", "b", "c"]);
    h.seal_unsent("a", "", copies("a", 200, 0, &[1, 2]), 208);
    h.seal_unsent("b", "", copies("b", 201, 0, &[1, 2]), 208);
    h.outbox_accepted(&env(2, "a"));
    assert_eq!(h.fail_unsent(BOB, "blocked"), ["b", "c"]);
    // a reached one of their devices: it stands as sent, here and on our own other device, and
    // no more of it goes to them.
    assert_eq!(bodies(&h), ["text a"]);
    assert_eq!(queued(&h), [("ee".to_string(), "own-a".to_string())]);
    let reasons: Vec<_> = h.unsent().iter().map(|m| m.failed.as_deref()).collect();
    assert_eq!(reasons, [Some("blocked"), Some("blocked")]);
    assert!(h.next_unsealed(BOB).is_none(), "nothing goes by itself now");
    assert!(h.unsent_convos().is_empty());
    // Failed is at rest too, and Retry is the same message, behind what else waits.
    let mut h = reopened(&h);
    h.queue_unsent(typed("d", BOB));
    assert_eq!(h.retry_unsent("b", 300), Some((BOB.to_string(), false)));
    assert_eq!(h.retry_unsent("b", 300), None, "already on its way");
    assert_eq!(h.next_unsealed(BOB).unwrap().msg_id, "d");
    let ids: Vec<_> = h.unsent().iter().map(|m| m.msg_id.as_str()).collect();
    assert_eq!(ids, ["c", "d", "b"]);
}

#[test]
fn an_envelope_the_relay_never_takes_fails_only_a_message_that_got_in_nowhere() {
    let mut h = with(&["a", "b"]);
    h.seal_unsent("a", "", copies("a", 200, 0, &[1, 2]), 208);
    h.seal_unsent("b", "", copies("b", 200, 0, &[1]), 208);
    assert_eq!(h.outbox_refused(&env(1, "a"), "no"), None);
    assert!(matches!(
        h.outbox_accepted(&env(2, "a")),
        Some(Settled::Out(_))
    ));
    assert!(matches!(
        h.outbox_refused(&env(1, "b"), "no"),
        Some(Settled::Failed(m)) if m.failed.as_deref() == Some("no")
    ));
    assert_eq!(bodies(&h), ["text a"]);
    assert_eq!(queued(&h), [("ee".to_string(), "own-a".to_string())]);
}

#[test]
fn a_copy_that_waited_is_not_posted_before_its_recipients_devices_are_looked_at() {
    let mut h = with(&["a"]);
    h.seal_unsent("a", "", copies("a", 200, 0, &[1, 2]), 208);
    assert_eq!(h.unsent_needs_check(&env(1, "a"), 200 + RECHECK_SECS), None);
    let late = 201 + RECHECK_SECS;
    assert_eq!(
        h.unsent_needs_check(&env(1, "a"), late),
        Some((BOB.to_string(), false))
    );
    assert_eq!(
        h.unsent_needs_check(&env(0xee, "own-a"), late),
        None,
        "a copy to our own device is not held by it"
    );
    // Device 2 was revoked, device 3 linked.
    let mut added = copies("a", 200, 0, &[3]);
    added.ours.clear();
    assert_eq!(h.recheck_unsent("a", &[mailbox(2)], added, 0, late), None);
    let to: Vec<_> = queued(&h).into_iter().map(|(to, _)| to).collect();
    assert_eq!(to, ["01", "ee", "03"]);
    assert_eq!(h.unsent_needs_check(&env(3, "a"), late), None);
    h.outbox_accepted(&env(1, "a"));
    assert!(matches!(
        h.outbox_accepted(&env(3, "a")),
        Some(Settled::Out(_))
    ));
}

/// The one device a message still waited for is gone: it is out.
#[test]
fn a_message_waiting_only_for_a_revoked_device_is_out() {
    let mut h = with(&["a"]);
    h.seal_unsent("a", "", copies("a", 200, 0, &[1, 2]), 208);
    h.outbox_accepted(&env(1, "a"));
    let out = h.recheck_unsent("a", &[mailbox(2)], SealedCopies::none(), 0, 300);
    assert!(matches!(out, Some(Settled::Out(_))));
}

#[test]
fn a_disappearing_message_does_not_vanish_unsent() {
    let mut h = History::new();
    h.set_timer(BOB, Some(30));
    h.queue_unsent(typed("a", BOB));
    h.queue_unsent(typed("b", BOB));
    h.seal_unsent("a", "", copies("a", 200, 30, &[1, 2]), 208);
    h.seal_unsent("b", "", copies("b", 200, 30, &[1, 2]), 208);
    assert_eq!(h.messages(BOB)[0].delete_at, Some(230));
    assert_eq!(h.reap(500), 0, "still on its way");
    // a got in nowhere for most of its time: sealed again, its time starts when it goes.
    h.outbox_accepted(&env(1, "b"));
    assert_eq!(h.renew_unsent("a", 205), Renewed::No, "as good as new");
    assert_eq!(h.renew_unsent("a", 500), Renewed::Unsealed);
    // b got in for one of their devices: the other's copy is sealed again, with its own time.
    assert_eq!(h.renew_unsent("b", 500), Renewed::TheRest);
    assert!(h.outbox_is_empty());
    let b = h.unsent_by_id("b").unwrap().sealed.clone().unwrap();
    assert_eq!((b.at, b.devices.len()), (500, 1));
    let rest = copies("b", 500, 30, &[2]);
    assert_eq!(h.recheck_unsent("b", &[], rest, 508, 500), None);
    assert_eq!(h.next_unsealed(BOB).unwrap().msg_id, "a");
    h.seal_unsent("a", "", copies("a", 500, 30, &[1, 2]), 508);
    let a = h.message(BOB, "a").unwrap();
    assert_eq!((a.sent_at, a.delete_at), (500, Some(530)));
    // Out, it disappears like any other: when the device that got it last loses it.
    h.outbox_accepted(&env(2, "b"));
    assert_eq!(h.reap(501), 0);
    assert_eq!(h.reap(530), 1);
}

/// One that failed and may be there all the same waits for the user however long its time was,
/// also after a restart; then its time starts anew, or it is out and gone.
#[test]
fn a_disappearing_message_in_doubt_does_not_vanish_before_the_user_has_seen_it() {
    let mut h = History::new();
    h.set_timer(BOB, Some(30));
    for id in ["a", "b"] {
        h.queue_unsent(typed(id, BOB));
        h.seal_unsent(id, "", copies(id, 200, 30, &[1]), 208);
        h.outbox_posting(&env(1, id));
        h.outbox_unanswered(&env(1, id), true);
    }
    assert_eq!(h.fail_unsent(BOB, "blocked").len(), 2);
    let mut h = reopened(&h);
    assert_eq!(h.reap(10_000), 0);
    assert!(h.unsent().iter().all(Unsent::in_doubt));
    h.retry_unsent("a", 10_000);
    assert_eq!(h.renew_unsent("a", 10_000), Renewed::Unsealed);
    h.seal_unsent("a", "", copies("a", 10_000, 30, &[1]), 10_008);
    assert_eq!(h.message(BOB, "a").unwrap().delete_at, Some(10_030));
    // They have b, it turns out.
    h.mark_receipt(BOB, &["b".to_string()], false);
    assert_eq!(h.reap(10_001), 1);
    assert_eq!(bodies(&h), ["text a"]);
}

/// Part of a group has a message and the rest cannot get it: it fails, says so, and sent again
/// goes to the rest only.
#[test]
fn a_group_message_that_reached_some_fails_and_is_sent_again_to_the_others() {
    let mut h = History::new();
    h.groups.insert("g".into(), GroupRecord::default());
    let mut m = typed("a", "g");
    m.group = true;
    h.queue_unsent(m);
    let mut c = copies("a", 200, 0, &[1, 2]);
    c.ours = vec![env(0xee, "a")];
    h.seal_unsent("a", "me", c, 380);
    h.outbox_accepted(&env(1, "a"));
    assert_eq!(h.fail_unsent("g", "no"), ["a"]);
    assert!(h.outbox_is_empty(), "nothing of it goes now");
    assert!(
        h.group_message("g", "a").is_some(),
        "it stands in the thread"
    );
    let mut h = reopened(&h);
    let why = h.unsent_by_id("a").unwrap().failed.clone().unwrap();
    assert!(why.contains("only some") && why.contains("no"), "{why}");
    assert!(h.retry_unsent("a", 300).is_some());
    let waits = h.unsent_by_id("a").unwrap().sealed.clone().unwrap();
    assert!(waits.needs_check(300), "who is without it is asked first");
    assert_eq!(waits.devices, [(mailbox(1), "key-1".to_string())]);
    assert!(waits.own.is_empty());
    let rest = copies("a", 200, 0, &[2]);
    assert_eq!(h.recheck_unsent("a", &[], rest, 380, 300), None);
    assert!(matches!(
        h.outbox_accepted(&env(2, "a")),
        Some(Settled::Out(_))
    ));
}

/// A device that is gone was not reached: a message that waited only for it, and fails, is
/// not taken for sent.
#[test]
fn a_device_that_is_gone_does_not_count_as_reached() {
    let mut h = with(&["a"]);
    h.seal_unsent("a", "", copies("a", 200, 0, &[1, 2]), 208);
    h.recheck_unsent("a", &[mailbox(2)], SealedCopies::none(), 0, 300);
    assert_eq!(h.fail_unsent(BOB, "no"), ["a"]);
    assert!(h.messages(BOB).is_empty());
    assert_eq!(h.unsealed(BOB).count(), 1);
}

/// Everyone else has left: there is nobody to wait for.
#[test]
fn a_message_to_nobody_is_out() {
    let mut h = with(&["a"]);
    let mut c = copies("a", 200, 0, &[]);
    c.ours.clear();
    assert!(matches!(
        h.seal_unsent("a", "", c, 0),
        Some(Settled::Out(_))
    ));
}

/// The clock is set back while something waits for a moment: it does not wait for hours.
#[test]
fn a_clock_set_back_does_not_hold_the_queue() {
    let mut h = History::new();
    h.outbox_push(vec![env(1, "soon")], 7_208);
    assert!(h.outbox_next(&mailbox(1), 7_200).is_none(), "its jitter");
    assert_eq!(h.outbox_next_due(7_200), Some(7_208));
    assert!(h.outbox_next(&mailbox(1), 100).is_some());
    assert_eq!(h.outbox_mailboxes_due(100), [mailbox(1)]);
}

/// A device linked to our account takes the history over, not what this one has to send: two
/// devices posting one outbox could not both honour a deletion.
#[test]
fn what_is_still_to_be_sent_does_not_travel_to_a_linked_device() {
    let mut h = with(&["a", "b"]);
    h.seal_unsent("a", "", copies("a", 200, 0, &[1]), 208);
    let there = History::import_plaintext(&h.export_plaintext()).unwrap();
    assert!(there.unsent().is_empty() && there.outbox_is_empty());
    assert_eq!(bodies(&there), ["text a"]);
    // Nor from a build that exported it.
    let old = History::import_plaintext(&serde_json::to_vec(&h).unwrap()).unwrap();
    assert!(old.unsent().is_empty() && old.outbox_is_empty());
}

/// What is in the outbox is sealed, and stays until it is in: nothing makes room for anything.
#[test]
fn a_full_outbox_drops_nothing_and_says_that_it_is_full() {
    let mut h = with(&["a"]);
    h.seal_unsent("a", "", copies("a", 200, 0, &[1]), 208);
    let before = h.outbox_len();
    for i in 0..600 {
        h.outbox_push(vec![env(9, &format!("edit-{i}"))], 0);
        assert_eq!(h.outbox_has_room(), h.outbox_len() < OUTBOX_FULL);
    }
    assert_eq!(h.outbox_len(), before + 600);
    assert_eq!(h.outbox_next(&mailbox(9), 300).unwrap().msg_id, "edit-0");
    assert_eq!(h.outbox_next(&mailbox(1), 300).unwrap().msg_id, "a");
}

/// The peer wiped the conversation for both while a message to them was on its way: that one
/// is not part of what they wiped. It goes, in a conversation that starts with it.
#[test]
fn a_chat_deleted_by_the_peer_keeps_what_is_still_to_be_sent() {
    let mut h = with(&["a", "b"]);
    h.record(BOB, Direction::Incoming, "old", "old", 1);
    h.seal_unsent("a", "", copies("a", 200, 0, &[1]), 208);
    h.apply(&InboundEvent::ChatDeleted {
        sender_identity_key: BOB.into(),
        sender_username: String::new(),
        upto: None,
    });
    assert!(h.messages(BOB).is_empty() && h.outbox_is_empty());
    let waiting: Vec<_> = h.unsealed(BOB).map(|m| m.msg_id.as_str()).collect();
    assert_eq!(waiting, ["a", "b"]);
}

#[test]
fn a_group_messages_own_copies_go_once_its_members_have_theirs() {
    let mut h = History::new();
    h.groups.insert("g".into(), GroupRecord::default());
    let mut m = typed("a", "g");
    m.group = true;
    h.queue_unsent(m);
    let mut c = copies("a", 200, 0, &[1, 2]);
    c.ours = vec![env(0xee, "a")]; // a group's copies all have the message's id
    h.seal_unsent("a", "me", c, 380);
    assert_eq!(
        h.group_message("g", "a").unwrap().sender.as_deref(),
        Some("me")
    );
    assert!(h.outbox_next(&mailbox(0xee), 210).is_none());
    h.outbox_accepted(&env(1, "a"));
    assert!(h.outbox_next(&mailbox(0xee), 210).is_none());
    assert!(matches!(
        h.outbox_accepted(&env(2, "a")),
        Some(Settled::Out(_))
    ));
    assert!(h.outbox_next(&mailbox(0xee), 210).is_some());
}

/// What came in a group while a message of ours waited there is new still once it went.
#[test]
fn what_came_in_a_group_while_we_waited_is_not_read() {
    let mut h = History::new();
    h.groups.insert("g".into(), GroupRecord::default());
    let mut m = typed("a", "g");
    m.group = true;
    h.queue_unsent(m);
    h.record_group_message("g", "bob", "b", "meanwhile", 150, None, None);
    h.seal_unsent("a", "me", copies("a", 200, 0, &[1]), 380);
    assert!(h.group_message("g", "a").is_some());
    assert_eq!(h.unseen_group_ids("g"), ["b"]);
}

#[test]
fn unsent_messages_say_nothing_about_a_dead_session() {
    let mut h = History::new();
    h.record(BOB, Direction::Incoming, "in", "hello", 1);
    for id in ["a", "b", "c", "d"] {
        h.queue_unsent(typed(id, BOB));
        h.seal_unsent(id, "", copies(id, 200, 0, &[1]), 208);
    }
    assert!(!h.session_looks_dead(BOB, 5000), "none of them got out");
    for id in ["a", "b", "c", "d"] {
        h.outbox_accepted(&env(1, id));
    }
    assert!(h.session_looks_dead(BOB, 5000));
}

/// A receipt that reaches a linked device before the copy of the message it is for.
#[test]
fn an_early_receipt_marks_the_message_when_it_comes() {
    let mut h = History::new();
    h.set_self_device("ab", false);
    h.set_self_primary_key("me");
    let device = |id: &str, key: &str| RosterDevice {
        device_id: id.into(),
        identity_key: key.into(),
        signing_key: String::new(),
    };
    let ours = vec![device("0", "me"), device("cd", "my-phone")];
    h.pin_roster("me", 0, 0, "me", ours).unwrap();
    let receipt = |seen| InboundEvent::Receipt {
        sender_identity_key: BOB.into(),
        ids: vec!["a".into()],
        seen,
    };
    h.apply(&receipt(true));
    h.apply(&receipt(false)); // out of order: "seen" sticks
    let mut h = reopened(&h);
    h.apply(&InboundEvent::SelfSentText {
        sender_identity_key: "my-phone".into(),
        peer_key: BOB.into(),
        peer_username: "bob".into(),
        msg_id: "a".into(),
        body: "hi".into(),
        sent_at: 5,
        reply: None,
        expire_secs: None,
        forwarded: false,
        sticker: None,
        after: None,
    });
    assert_eq!(h.message(BOB, "a").unwrap().status, DeliveryStatus::Seen);
    assert!(h.early_receipts.is_empty());
    // Someone else's receipt for the same id marks nothing.
    h.apply(&InboundEvent::Receipt {
        sender_identity_key: "mallory".into(),
        ids: vec!["later".into()],
        seen: true,
    });
    h.record(BOB, Direction::Outgoing, "later", "x", 9);
    assert_eq!(
        h.message(BOB, "later").unwrap().status,
        DeliveryStatus::Sent
    );
}

/// The receipt is from a device of theirs that this one has not heard of: it counts once their
/// roster says it is theirs, and not before.
#[test]
fn a_receipt_from_a_device_not_known_yet_counts_once_it_is() {
    let mut h = History::new();
    h.set_self_device("ab", false);
    h.record(BOB, Direction::Outgoing, "a", "hi", 5);
    h.apply(&InboundEvent::Receipt {
        sender_identity_key: "bobs-laptop".into(),
        ids: vec!["a".into()],
        seen: true,
    });
    assert_eq!(h.message(BOB, "a").unwrap().status, DeliveryStatus::Sent);
    let device = |id: &str, key: &str| RosterDevice {
        device_id: id.into(),
        identity_key: key.into(),
        signing_key: String::new(),
    };
    h.pin_roster(
        "bob",
        0,
        1,
        BOB,
        vec![device("0", BOB), device("cd", "bobs-laptop")],
    )
    .unwrap();
    assert_eq!(h.message(BOB, "a").unwrap().status, DeliveryStatus::Seen);
}

/// Without another device of ours there is no copy to wait for.
#[test]
fn a_single_device_keeps_no_receipts() {
    let mut h = History::new();
    h.set_self_primary_key("me");
    h.mark_receipt(BOB, &["x".to_string()], true);
    assert!(h.early_receipts.is_empty());
}

/// The recipient is blocked while the first copies are being posted: the relay may have them,
/// so the message stays as sealed, in its thread, and is in doubt. An answer that comes after
/// all says what it is.
#[test]
fn a_message_that_fails_while_it_is_posted_is_in_doubt_until_the_answer() {
    let sent = || {
        let mut h = with(&["a"]);
        h.seal_unsent("a", "", copies("a", 200, 0, &[1, 2]), 208);
        h.outbox_posting(&env(1, "a"));
        assert_eq!(h.fail_unsent(BOB, "blocked"), ["a"]);
        assert_eq!(
            queued(&h),
            [("ee".to_string(), "own-a".to_string())],
            "no more of it goes to them; our own device gets what is in the thread here"
        );
        h
    };
    let mut h = sent();
    let m = h.unsent_by_id("a").unwrap();
    assert!(m.in_doubt() && m.failed.as_deref().unwrap().contains("blocked"));
    assert_eq!(bodies(&h), ["text a"], "where it was");
    assert!(!h.edit_unsealed("a", "other"), "an edit has to reach them");
    // It got in: they have it, and it is shown as any other they have.
    assert!(matches!(
        h.outbox_accepted(&env(1, "a")),
        Some(Settled::Out(m)) if m.failed.is_none()
    ));
    assert!(h.unsent().is_empty());
    // Refused, or no answer: as before.
    let mut h = sent();
    assert_eq!(h.outbox_refused(&env(1, "a"), "no"), None);
    assert!(h.unsent_by_id("a").unwrap().in_doubt());
    let mut h = sent();
    h.outbox_unanswered(&env(1, "a"), true);
    assert!(h.unsent_by_id("a").unwrap().in_doubt());
    assert_eq!(h.cancel_unsent("a"), Some(true), "its deletion follows it");
    // They say they have it.
    let mut h = sent();
    h.mark_receipt(BOB, &["a".to_string()], false);
    assert!(h.unsent().is_empty());
    assert_eq!(h.messages(BOB)[0].status, DeliveryStatus::Delivered);
}

/// No post of it was out, none ended without an answer: nobody has it, and it says so. After a
/// restart that is no longer known.
#[test]
fn a_message_nobody_can_have_is_not_in_doubt() {
    let sealed = || {
        let mut h = with(&["a"]);
        h.seal_unsent("a", "", copies("a", 200, 0, &[1]), 208);
        h
    };
    let mut h = sealed();
    h.outbox_posting(&env(1, "a"));
    h.outbox_unanswered(&env(1, "a"), false); // no connection
    h.fail_unsent(BOB, "blocked");
    let m = h.unsent_by_id("a").unwrap();
    assert!(!m.in_doubt() && m.failed.as_deref() == Some("blocked"));
    assert!(h.messages(BOB).is_empty() && h.edit_unsealed("a", "other"));
    let mut h = reopened(&sealed());
    h.fail_unsent(BOB, "blocked");
    assert!(h.unsent_by_id("a").unwrap().in_doubt());
}

/// A disappearing message waited so long that it is sealed afresh, its first post still out; then
/// it fails. They may have it, and that is known after a restart as well: deleting it is told
/// them.
#[test]
fn a_message_only_typed_again_is_in_doubt_after_a_restart_too() {
    let mut h = with(&["a", "b"]);
    h.set_timer(BOB, Some(40));
    h.seal_unsent("a", "", copies("a", 200, 40, &[1]), 208);
    h.outbox_posting(&env(1, "a"));
    assert_eq!(h.renew_unsent("a", 220), Renewed::Unsealed);
    h.fail_unsent(BOB, "blocked");
    for mut h in [reopened(&h), h] {
        assert!(h.unsent_by_id("a").unwrap().in_doubt());
        assert!(!h.unsent_by_id("b").unwrap().in_doubt(), "never sealed");
        assert_eq!(h.cancel_unsent("a"), Some(true));
        assert_eq!(h.cancel_unsent("b"), Some(false));
    }
    // Written only where there is something to say, and a build that did not say it is read.
    let bare = serde_json::to_string(&typed("a", BOB)).unwrap();
    assert!(!bare.contains("maybe_there"));
    assert_eq!(
        serde_json::from_str::<Unsent>(&bare).unwrap(),
        typed("a", BOB)
    );
}

/// Sent again, it is sealed for every device not known to have it. The late answer of the old
/// post does not make it "out" while the others have not been asked for.
#[test]
fn a_message_in_doubt_sent_again_goes_to_everyone_not_known_to_have_it() {
    let mut h = with(&["a"]);
    h.seal_unsent("a", "", copies("a", 200, 0, &[1, 2]), 208);
    h.outbox_posting(&env(1, "a"));
    h.fail_unsent(BOB, "blocked");
    assert!(h.retry_unsent("a", 300).is_some());
    let sealed = |h: &History| h.unsent_by_id("a").unwrap().sealed.clone().unwrap();
    assert!(sealed(&h).needs_check(300) && sealed(&h).devices.is_empty());
    assert_eq!(h.outbox_accepted(&env(1, "a")), None);
    assert_eq!(sealed(&h).devices, [(mailbox(1), "key-1".to_string())]);
    assert_eq!(
        h.recheck_unsent("a", &[], copies("a", 200, 0, &[2]), 308, 300),
        None
    );
    assert!(matches!(
        h.outbox_accepted(&env(2, "a")),
        Some(Settled::Out(_))
    ));
    assert_eq!(bodies(&h), ["text a"], "once");
}

/// A group message whose first copy was being posted when we could no longer send there.
#[test]
fn a_group_message_in_doubt_stays_failed_when_one_member_has_it() {
    let mut h = History::new();
    h.groups.insert("g".into(), GroupRecord::default());
    let mut m = typed("a", "g");
    m.group = true;
    h.queue_unsent(m);
    let mut c = copies("a", 200, 0, &[1, 2]);
    c.ours = vec![env(0xee, "a")];
    h.seal_unsent("a", "me", c, 380);
    h.outbox_posting(&env(1, "a"));
    h.fail_unsent("g", "no");
    let why = h.unsent_by_id("a").unwrap().failed.clone().unwrap();
    assert!(why.contains("some of the group may"), "{why}");
    assert_eq!(h.outbox_accepted(&env(1, "a")), None, "the other has not");
    let m = h.unsent_by_id("a").unwrap();
    assert!(m.in_doubt());
    assert_eq!(m.sealed.as_ref().unwrap().devices.len(), 1);
}

/// It was taken out of the thread while its copy was being posted (they deleted the chat), and
/// failed: that the copy got in does not make a message shown nowhere "out".
#[test]
fn a_message_typed_again_stays_when_its_old_copy_gets_in() {
    let mut h = with(&["a"]);
    h.seal_unsent("a", "", copies("a", 200, 0, &[1]), 208);
    h.outbox_posting(&env(1, "a"));
    h.apply(&InboundEvent::ChatDeleted {
        sender_identity_key: BOB.into(),
        sender_username: String::new(),
        upto: None,
    });
    h.fail_unsent(BOB, "blocked");
    assert_eq!(h.outbox_accepted(&env(1, "a")), None);
    assert_eq!(h.unsealed(BOB).count(), 1);
    assert!(h.unsent_by_id("a").unwrap().in_doubt());
}

/// The relay refuses for good what it left unanswered before: it does not have it.
#[test]
fn a_refusal_ends_the_doubt() {
    let mut h = with(&["a"]);
    h.seal_unsent("a", "", copies("a", 200, 0, &[1]), 208);
    let mut h = reopened(&h);
    h.outbox_posting(&env(1, "a"));
    assert!(matches!(
        h.outbox_refused(&env(1, "a"), "too long"),
        Some(Settled::Failed(m)) if !m.in_doubt() && m.failed.as_deref() == Some("too long")
    ));
}

/// The contact has another key now: what may have reached the old one is typed again, to go to
/// the new.
#[test]
fn a_message_in_doubt_moves_to_the_accepted_key() {
    let mut h = with(&["a"]);
    h.seal_unsent("a", "", copies("a", 200, 0, &[1]), 208);
    h.outbox_posting(&env(1, "a"));
    h.fail_unsent(BOB, "their key changed");
    h.move_unsent(BOB, "bob-new");
    assert!(h.messages(BOB).is_empty());
    let m = h.unsealed("bob-new").next().unwrap();
    assert!(m.msg_id == "a" && !m.in_doubt() && m.failed.is_some());
    assert_eq!(h.retry_unsent("a", 300).unwrap().0, "bob-new");
}

/// A device owed a message is owed it no more once there is a copy for it: from a look at the
/// devices, or from the message being sealed afresh.
#[test]
fn a_copy_that_is_sealed_after_all_is_not_owed_any_more() {
    let keyless = |id: &str| {
        let mut c = copies(id, 200, 0, &[1]);
        c.owed = vec![Owed {
            msg_id: id.into(),
            convo: BOB.into(),
            group: false,
            mailbox: mailbox(2),
            key: "key-2".into(),
            ours: false,
            since: 200,
        }];
        c
    };
    let mut h = with(&["a"]);
    h.seal_unsent("a", "", keyless("a"), 208);
    assert!(h.owes("key-2") && h.owed_in(BOB).is_empty(), "on its way");
    let mut again = h.clone();
    h.recheck_unsent("a", &[], copies("a", 200, 0, &[2]), 0, 220);
    assert!(!h.owes("key-2"));
    again.unseal_unsent("a");
    again.seal_unsent("a", "", copies("a", 230, 0, &[1, 2]), 238);
    assert!(!again.owes("key-2"));
    // Kept through a restart, and what the user takes back is not sent after all.
    let mut h = with(&["b"]);
    h.seal_unsent("b", "", keyless("b"), 208);
    h.outbox_accepted(&env(1, "b"));
    let mut h = reopened(&h);
    let owed = h.owed_in(BOB);
    assert_eq!((owed.len(), h.owed_at(&mailbox(2)).len()), (1, 1));
    assert_eq!(h.as_sent(&owed[0], 300).unwrap().body, "text b");
    h.delete_message(BOB, "b");
    assert!(h.as_sent(&owed[0], 300).is_none());
}

/// What a device is owed of a conversation goes before what is new there; not what it is owed
/// elsewhere, nor another device's, nor what is on its way itself.
#[test]
fn what_is_owed_goes_before_what_is_new() {
    let owed = |id: &str, convo: &str, key: &str| Owed {
        msg_id: id.into(),
        convo: convo.into(),
        group: false,
        mailbox: mailbox(2),
        key: key.into(),
        ours: false,
        since: 200,
    };
    let mut h = with(&["later"]);
    assert!(!h.owed_before(BOB, "new", "key-2"));
    h.owe(vec![
        owed("a", BOB, "key-2"),
        owed("b", BOB, "key-2"),
        owed("c", "carol-key", "key-3"),
        owed("later", BOB, "key-4"),
    ]);
    assert!(h.owed_before(BOB, "new", "key-2"));
    assert!(h.owed_before(BOB, "b", "key-2"));
    assert!(!h.owed_before(BOB, "a", "key-2"), "the oldest");
    assert!(!h.owed_before(BOB, "new", "key-3"));
    assert!(!h.owed_before(BOB, "new", "key-4"));
    for id in ["a", "b"] {
        h.no_longer_owed(id, &mailbox(2));
    }
    assert!(!h.owed_before(BOB, "new", "key-2"));
}

/// A lock: what is sealed may go for minutes without the history, in its order — a
/// disappearing message only while it may still go as it was sealed.
#[test]
fn what_a_lock_leaves_may_go_for_minutes_but_not_past_a_messages_own_time() {
    let mut h = with(&["a", "week", "brief"]);
    h.seal_unsent("a", "", copies("a", 200, 0, &[1]), 0);
    h.seal_unsent("week", "", copies("week", 200, 7 * 86_400, &[1]), 0);
    h.seal_unsent("brief", "", copies("brief", 200, 60, &[1]), 0);
    h.outbox_push(vec![env(1, "an edit")], 0);
    let ready = h.outbox_ready(&mailbox(1), 205);
    let ready: Vec<_> = ready.iter().map(|(e, t)| (&*e.msg_id, *t)).collect();
    let long = 205 + AFTER_LOCK_SECS;
    assert_eq!(
        ready,
        [
            ("a", long),
            ("week", long),
            ("brief", 215),
            ("an edit", long)
        ]
    );
}

/// One that got in while the history was locked is out if its recipient's devices had been
/// looked at just before; else they are compared first, and one added since gets it too.
#[test]
fn a_message_that_got_in_long_after_a_lock_is_out_once_its_devices_were_compared() {
    let sealed = |expire| {
        let mut h = with(&["a"]);
        h.seal_unsent("a", "", copies("a", 200, expire, &[1, 2]), 0);
        h
    };
    let mut h = sealed(0);
    assert_eq!(h.outbox_landed(&env(1, "a"), 205, 5000), None);
    let last = h.outbox_landed(&env(2, "a"), 205, 5000);
    assert!(matches!(last, Some(Settled::Out(_))));

    let mut h = sealed(0);
    assert_eq!(h.outbox_landed(&env(1, "a"), 205, 5000), None);
    assert_eq!(h.outbox_landed(&env(2, "a"), 260, 5000), None);
    let mut h = reopened(&h);
    assert_eq!(h.unsent_convos(), [(BOB.to_string(), false)]);
    let waiting = h.sealed_unsent(BOB);
    assert!(waiting[0].sealed.as_ref().unwrap().needs_check(5000));
    let mut added = copies("a", 200, 0, &[3]);
    added.ours.clear();
    assert_eq!(h.recheck_unsent("a", &[], added, 0, 5000), None);
    let last = h.outbox_accepted(&env(3, "a"));
    assert!(matches!(last, Some(Settled::Out(_))));

    // Most of its time is over: nobody is given it now.
    let mut h = sealed(60);
    assert_eq!(h.outbox_landed(&env(1, "a"), 214, 5000), None);
    let last = h.outbox_landed(&env(2, "a"), 214, 5000);
    assert!(matches!(last, Some(Settled::Out(_))));
}
