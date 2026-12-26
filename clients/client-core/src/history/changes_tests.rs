//! Edits and deletions that arrive in any order, from any device (`history::changes`).

use super::changes::{EARLY_KEPT, MAX_ID};
use super::*;

pub(super) const BOB: &str = "bob-key";
const LAPTOP: &str = "bob-laptop";
pub(super) const PHONE: &str = "my-phone";

pub(super) fn device(id: &str, key: &str) -> RosterDevice {
    RosterDevice {
        device_id: id.into(),
        identity_key: key.into(),
        signing_key: String::new(),
    }
}

/// This is our laptop; our primary device is the phone. Bob is a contact.
pub(super) fn mine() -> History {
    let mut h = History::new();
    h.set_self_device("ab", false);
    h.set_self_primary_key("me");
    let ours = vec![device("0", "me"), device("ee", PHONE)];
    h.pin_roster("me", 0, 1, "me", ours).unwrap();
    h.pin_contact("bob", BOB, false);
    h
}

fn bob_links_a_laptop(h: &mut History) {
    h.pin_roster(
        "bob",
        0,
        1,
        BOB,
        vec![device("0", BOB), device("cd", LAPTOP)],
    )
    .unwrap();
}

pub(super) fn text(from: &str, id: &str, body: &str) -> InboundEvent {
    InboundEvent::Message {
        sender_identity_key: from.into(),
        sender_username: "bob".into(),
        msg_id: id.into(),
        body: body.into(),
        sent_at: 100,
        reply: None,
        expire_secs: None,
        forwarded: false,
        sticker: None,
    }
}

fn passed_on(id: &str, body: &str) -> InboundEvent {
    InboundEvent::ForwardedIncoming {
        sender_identity_key: PHONE.into(),
        from_key: BOB.into(),
        from_username: "bob".into(),
        msg_id: id.into(),
        body: body.into(),
        sent_at: 100,
        reply: None,
        attachment: None,
        expire_secs: None,
        sticker: None,
    }
}

fn own_copy(id: &str, body: &str) -> InboundEvent {
    InboundEvent::SelfSentText {
        sender_identity_key: PHONE.into(),
        peer_key: BOB.into(),
        peer_username: "bob".into(),
        msg_id: id.into(),
        body: body.into(),
        sent_at: 100,
        reply: None,
        expire_secs: None,
        forwarded: false,
        after: None,
        sticker: None,
    }
}

fn edited(from: &str, id: &str, body: &str) -> InboundEvent {
    InboundEvent::MessageEdited {
        sender_identity_key: from.into(),
        sender_username: "bob".into(),
        msg_id: id.into(),
        body: body.into(),
        at: None,
    }
}

pub(super) fn deleted(from: &str, id: &str) -> InboundEvent {
    InboundEvent::MessageDeleted {
        sender_identity_key: from.into(),
        sender_username: "bob".into(),
        msg_id: id.into(),
    }
}

pub(super) fn told(from: &str, change: Change, theirs: bool) -> InboundEvent {
    InboundEvent::SelfChanged {
        sender_identity_key: from.into(),
        peer_key: BOB.into(),
        change,
        theirs,
    }
}

pub(super) fn reopened(h: &History) -> History {
    History::open(&[7; 32], &h.seal(&[7; 32]))
}

fn bodies(h: &History) -> Vec<&str> {
    h.messages(BOB).iter().map(|m| m.body.as_str()).collect()
}

#[test]
fn a_change_that_comes_first_is_applied_when_its_message_does() {
    let mut h = mine();
    bob_links_a_laptop(&mut h);
    h.apply(&edited(LAPTOP, "a", "teh"));
    h.apply(&edited(LAPTOP, "a", "the"));
    h.apply(&deleted(BOB, "b"));
    assert!(bodies(&h).is_empty());
    let mut h = reopened(&h);
    h.apply(&text(BOB, "a", "tehh"));
    h.apply(&text(BOB, "b", "never seen"));
    h.apply(&text(BOB, "c", "c"));
    assert_eq!(bodies(&h), ["the", "c"]);
    assert!(h.message(BOB, "a").unwrap().edited);
    assert!(h.early_changes.is_empty());
}

#[test]
fn a_change_from_a_device_not_heard_of_waits_for_the_roster_that_names_it() {
    let mut h = mine();
    h.apply(&text(BOB, "a", "a"));
    h.apply(&text(BOB, "b", "b"));
    h.apply(&deleted(LAPTOP, "a"));
    h.apply(&deleted("mallory", "b"));
    assert_eq!(bodies(&h), ["a", "b"], "whose device is it?");
    let mut h = reopened(&h);
    bob_links_a_laptop(&mut h);
    assert_eq!(bodies(&h), ["b"]);
}

/// Only what the sender's own account sent, and in the conversation with it.
#[test]
fn nobody_changes_what_someone_else_sent() {
    let mut h = mine();
    h.pin_contact("carol", "carol-key", false);
    h.record(BOB, Direction::Outgoing, "ours", "ours", 1);
    h.apply(&text(BOB, "theirs", "theirs"));
    for from in [BOB, "carol-key"] {
        h.apply(&deleted(from, "ours"));
        h.apply(&edited(from, "ours", "x"));
    }
    h.apply(&deleted("carol-key", "theirs"));
    // A contact cannot speak as one of our devices…
    for theirs in [false, true] {
        for id in ["ours", "theirs"] {
            h.apply(&told(BOB, Change::delete(id), theirs));
            h.apply(&told("carol-key", Change::edit(id, "x"), theirs));
        }
        let whole = Change::delete_conversation(Some(h.conversation_upto(BOB, 9)));
        h.apply(&told(BOB, whole, theirs));
        h.apply(&told(BOB, Change::delete_conversation(None), theirs));
    }
    // …and one of our devices is taken at its word about whose message it is.
    h.apply(&told(PHONE, Change::delete("ours"), true));
    h.apply(&told(PHONE, Change::delete("theirs"), false));
    assert_eq!(bodies(&h), ["ours", "theirs"]);
}

#[test]
fn what_our_other_device_changed_is_changed_here() {
    let mut h = mine();
    // In either order: its copies of messages wait out a jitter, and others may write between.
    h.apply(&told(PHONE, Change::delete("b"), false));
    h.apply(&own_copy("a", "teh"));
    h.apply(&own_copy("b", "no"));
    h.apply(&told(PHONE, Change::edit("a", "the"), false));
    assert_eq!(bodies(&h), ["the"]);
    // What the peer changed, told only to our primary device.
    h.apply(&text(BOB, "c", "c"));
    h.apply(&told(PHONE, Change::delete("c"), true));
    assert_eq!(bodies(&h), ["the"]);
    let whole = Change::delete_conversation(Some(h.conversation_upto(BOB, 9)));
    h.apply(&told(PHONE, whole, false));
    assert!(bodies(&h).is_empty());
    assert!(h.pinned_contact_key("bob").is_some());
}

/// Deleted here on one device while its copies wait on the one it was sent from: no more of
/// them go.
#[test]
fn a_message_deleted_on_another_device_goes_no_further() {
    let mut h = mine();
    h.queue_unsent(Unsent {
        msg_id: "a".into(),
        convo: BOB.into(),
        username: "bob".into(),
        group: false,
        body: "a".into(),
        reply: None,
        attachment: None,
        forwarded: false,
        typed_at: 1,
        sealed: None,
        not_for: Vec::new(),
        epoch: None,
        failed: None,
        posts: Posts::default(),
        sticker: None,
        picture: None,
    });
    let to = |byte: u8| protocol_types::Envelope {
        to: protocol_types::IdentityHash::from_hex(&format!("{byte:02x}").repeat(32)).unwrap(),
        ciphertext: "sealed".into(),
        kind: protocol_types::PayloadKind::Message,
        msg_id: "a".into(),
        expires_at: None,
        wake: protocol_types::WakeClass::None,
        raw_identifier: None,
    };
    let copies = SealedCopies {
        sent_at: 1,
        theirs: vec![(to(1), BOB.into()), (to(2), LAPTOP.into())],
        ..SealedCopies::none()
    };
    h.seal_unsent("a", "", copies, 0);
    h.outbox_accepted(&to(1));
    h.apply(&told(PHONE, Change::delete("a"), false));
    assert!(h.outbox_is_empty() && h.unsent().is_empty() && bodies(&h).is_empty());
}

/// Our primary device was away while the message came and was deleted; back, it passes on what
/// it finds first: the message.
#[test]
fn a_deleted_message_passed_on_late_does_not_come_back() {
    let mut h = mine();
    for id in ["a", "b", "c"] {
        h.apply(&text(BOB, id, id));
    }
    h.apply(&deleted(BOB, "a"));
    h.delete_message(BOB, "b"); // only here
    let mut h = reopened(&h);
    for id in ["a", "b", "c", "d"] {
        h.apply(&passed_on(id, id));
    }
    assert_eq!(bodies(&h), ["c", "d"]);
    // So with the whole conversation, and nothing makes a contact or a request of it.
    h.delete_conversation(BOB);
    h.remove_contact("bob");
    h.apply(&passed_on("c", "c"));
    assert!(bodies(&h).is_empty() && h.contacts().is_empty());
    // History taken over from another device brings back what was deleted only here.
    let mut other = History::new();
    for id in ["a", "b"] {
        other.apply(&text(BOB, id, id));
    }
    h.merge_from(&other);
    assert_eq!(bodies(&h), ["b"]);
}

fn chat_deleted(from: &str, upto: Option<Upto>) -> InboundEvent {
    InboundEvent::ChatDeleted {
        sender_identity_key: from.into(),
        sender_username: "bob".into(),
        upto,
    }
}

/// A conversation deleted elsewhere hours ago, by the peer or on our other device: what either
/// side wrote since, or that the one who deleted it had not got yet, is not part of it.
#[test]
fn a_chat_deleted_elsewhere_long_ago_leaves_what_came_since() {
    for ours in [false, true] {
        let mut h = mine();
        h.apply(&text(BOB, "a", "a"));
        h.apply(&own_copy("b", "b"));
        let had = h.conversation_upto(BOB, 100);
        h.record_call_event(BOB, "Missed call", 90);
        h.apply(&own_copy("c", "c"));
        h.apply(&text(BOB, "d", "d"));
        h.record_call_event(BOB, "Missed call", 110);
        let mut h = reopened(&h);
        let late = match ours {
            true => told(PHONE, Change::delete_conversation(Some(had)), false),
            false => chat_deleted(BOB, Some(had.flipped())),
        };
        h.apply(&late);
        assert_eq!(bodies(&h), ["c", "d", "Missed call"], "ours: {ours}");
        // Told of it twice, or of a message it had by a copy that comes only now.
        h.apply(&late);
        h.apply(&own_copy("b", "b"));
        h.apply(&passed_on("a", "a"));
        h.apply(&text(BOB, "e", "e"));
        assert_eq!(bodies(&h), ["c", "d", "Missed call", "e"], "ours: {ours}");
    }
}

/// One that does not say how far was sent to our primary device only, which was away. What it
/// passes on is what it deleted itself, not what the others have had since.
#[test]
fn a_chat_deleted_by_an_older_client_is_passed_on_with_what_it_deleted() {
    let mut phone = History::new();
    phone.pin_contact("bob", BOB, false);
    let mut laptop = mine();
    for h in [&mut phone, &mut laptop] {
        h.apply(&text(BOB, "a", "a"));
        h.record(BOB, Direction::Outgoing, "b", "b", 100);
    }
    phone.record_call_event(BOB, "Missed call", 101);
    laptop.apply(&text(BOB, "c", "c"));
    let mut event = chat_deleted(BOB, None);
    phone.note_upto(&mut event);
    phone.apply(&event);
    assert!(bodies(&phone).is_empty());
    let InboundEvent::ChatDeleted { upto, .. } = event else {
        unreachable!()
    };
    laptop.apply(&told(PHONE, Change::delete_conversation(upto), true));
    assert_eq!(bodies(&laptop), ["c"]);
    laptop.apply(&passed_on("c", "c"));
    laptop.apply(&passed_on("d", "d"));
    assert_eq!(bodies(&laptop), ["c", "d"]);
}

/// Of what the deletion names nothing is here (a device that took over no history): by time.
#[test]
fn a_chat_deleted_elsewhere_goes_by_time_when_nothing_it_names_is_here() {
    let mut h = mine();
    h.record(BOB, Direction::Incoming, "old", "old", 50);
    h.record(BOB, Direction::Incoming, "new", "new", 150);
    let upto = Upto {
        sent: vec!["elsewhere".into()],
        got: vec![],
        at: 100,
    };
    h.apply(&chat_deleted(BOB, Some(upto)));
    assert_eq!(bodies(&h), ["new"]);
    // One that says nothing takes all there is.
    h.apply(&chat_deleted(BOB, None));
    assert!(bodies(&h).is_empty());
}

/// From a device not heard of yet, theirs or ours: it waits for the roster, and what is written
/// meanwhile is not lost.
#[test]
fn the_deletion_of_a_chat_waits_for_the_roster_that_names_its_sender() {
    for ours in [false, true] {
        let mut h = mine();
        h.apply(&text(BOB, "a", "a"));
        let had = h.conversation_upto(BOB, 100);
        let new = "new-device";
        h.apply(&match ours {
            true => told(new, Change::delete_conversation(Some(had)), false),
            false => chat_deleted(new, Some(had.flipped())),
        });
        h.apply(&text(BOB, "b", "b"));
        let mut h = reopened(&h);
        assert_eq!(bodies(&h), ["a", "b"]);
        let (name, first) = if ours { ("alice", "me") } else { ("bob", BOB) };
        let devices = vec![device("0", first), device("9", new)];
        h.pin_roster(name, 0, 1, first, devices).unwrap();
        assert_eq!(bodies(&h), ["b"], "ours: {ours}");
    }
}

/// What was deleted only here came back with history from another device: it is a message like
/// any other again, and what its sender does with it counts.
#[test]
fn a_message_that_came_back_is_changed_like_any_other() {
    let mut h = mine();
    for id in ["a", "b"] {
        h.apply(&text(BOB, id, id));
    }
    let other = h.clone();
    h.delete_message(BOB, "a");
    h.delete_conversation(BOB);
    h.merge_from(&other);
    assert_eq!(bodies(&h), ["a", "b"]);
    h.apply(&deleted(BOB, "a"));
    h.apply(&edited(BOB, "b", "b2"));
    assert_eq!(bodies(&h), ["b2"]);
}

/// What an account keeps is bounded, whatever one sender does.
#[test]
fn a_flood_of_changes_pushes_out_only_the_senders_own() {
    let mut h = mine();
    h.apply(&deleted(LAPTOP, "kept"));
    for n in 0..1000 {
        h.apply(&edited(BOB, &format!("n{n}"), "x"));
    }
    h.apply(&edited(BOB, &"i".repeat(65), "x"));
    assert!(h.early_changes.len() <= 65);
    h.apply(&text(BOB, "kept", "kept"));
    bob_links_a_laptop(&mut h);
    assert!(h.message(BOB, "kept").is_none());
    // The text they hold is bounded too.
    let big = "x".repeat(20_000);
    for n in 0..60 {
        h.apply(&edited(LAPTOP, &format!("m{n}"), &big));
    }
    assert!(h.seal(&[1; 32]).len() < 600_000);
    // So is what the deletion of a conversation names, and whoever says they are a device of ours.
    let named = |n: usize, id: &str| Upto {
        sent: vec![id.to_string(); 1_000],
        got: vec![id.to_string(); 1_000],
        at: n as u64,
    };
    for n in 0..300 {
        for (peer, id) in [
            (format!("peer{n}"), "a-message-id".to_string()),
            (format!("peer{n}"), "i".repeat(MAX_ID + 1)),
            ("p".repeat(30_000), String::new()),
        ] {
            h.apply(&InboundEvent::SelfChanged {
                sender_identity_key: format!("stranger{}", n % 8),
                peer_key: peer,
                change: Change::delete_conversation(Some(named(n, &id))),
                theirs: false,
            });
        }
    }
    assert!(h.early_changes.len() <= EARLY_KEPT);
    assert!(h.seal(&[1; 32]).len() < 600_000);
    for n in 0..3000 {
        h.remember_gone(&format!("c{}", n % 2), &format!("g{n}"), true, false, n);
    }
    assert_eq!(h.gone.iter().filter(|g| g.convo == "c1").count(), 512);
}

#[test]
fn a_later_change_replaces_an_earlier_one_that_waits() {
    let pending = |id: &str, change: Change| PendingChange {
        id: id.into(),
        convo: BOB.into(),
        username: "bob".into(),
        change,
        sealed_for: Vec::new(),
        without: Vec::new(),
        aside: None,
    };
    let mut h = History::new();
    h.queue_change(pending("1", Change::edit("a", "x")));
    h.queue_change(pending("2", Change::edit("b", "x")));
    h.queue_change(pending("3", Change::delete("a")));
    let ids =
        |h: &History| -> Vec<String> { h.pending_changes().iter().map(|c| c.id.clone()).collect() };
    assert_eq!(ids(&h), ["2", "3"]);
    h.queue_change(pending("4", Change::delete_conversation(None)));
    assert_eq!(ids(&reopened(&h)), ["4"]);
    h.change_done("4");
    // Nothing of all this is in the file while there is nothing to keep.
    let v: serde_json::Value = serde_json::to_value(&h).unwrap();
    for field in ["changes", "early_changes", "gone"] {
        assert!(v.get(field).is_none(), "{field}");
    }
}

/// An edit from a device not known yet is kept; one more comes once it is known. The first is
/// not made again later, when their devices are looked at anew.
#[test]
fn an_edit_that_waited_does_not_come_back_over_a_later_one() {
    let mut h = mine();
    h.apply(&text(BOB, "a", "one"));
    h.apply(&edited(LAPTOP, "a", "two"));
    assert_eq!(bodies(&h), ["one"]);
    h.device_owner.insert(LAPTOP.into(), BOB.into());
    h.contact_rosters.insert(
        "bob".into(),
        RosterPin {
            binding_seq: 0,
            seq: 0,
            primary_key: BOB.into(),
            devices: vec![device("0", BOB), device("cd", LAPTOP)],
        },
    );
    h.apply(&edited(LAPTOP, "a", "three"));
    assert_eq!(bodies(&h), ["three"]);
    bob_links_a_laptop(&mut h);
    assert_eq!(bodies(&h), ["three"]);
}

/// What waits only for a device without keys stays on the list, across a restart, for as long as
/// the relay keeps a message; and it is not kept without end.
#[test]
fn a_change_set_aside_waits_for_its_device() {
    let mut h = History::new();
    let laptop = ("laptop-box".to_string(), LAPTOP.to_string());
    let pending = |n: usize| PendingChange {
        id: format!("c{n}"),
        convo: BOB.into(),
        username: "bob".into(),
        change: Change::delete(&format!("m{n}")),
        sealed_for: Vec::new(),
        without: vec![laptop.clone()],
        aside: None,
    };
    h.queue_change(pending(0));
    assert!(
        h.changes_wait_for(10).is_empty(),
        "not looked for by itself yet"
    );
    assert!(h.change_waits_for(LAPTOP), "told once it is heard from");
    h.set_change_aside("c0", 10);
    h.set_change_aside("c0", 20);
    let mut h = reopened(&h);
    assert_eq!(h.changes_wait_for(30), [LAPTOP]);
    assert!(h.change_waits_for(LAPTOP) && h.change_waits_for("laptop-box"));
    assert!(!h.change_waits_for(PHONE));
    h.change_sealed_for("c0", vec![laptop.clone()], Vec::new());
    assert!(!h.change_waits_for(LAPTOP));
    h.change_done("c0");
    for n in 1..1010 {
        h.queue_change(pending(n));
        h.set_change_aside(&format!("c{n}"), 10);
    }
    assert_eq!(h.pending_changes().len(), 1000);
    assert_eq!(h.pending_changes()[0].id, "c10");
    assert!(h.changes_wait_for(10 + 31 * 24 * 3600).is_empty());
    assert!(h.pending_changes().is_empty());
}

/// Bob is blocked while the deletion of a message, and an edit of another, still wait for one of
/// his devices: neither goes, whether or not the change is on record, and both are set aside for
/// that device alone. What waits for our own devices does.
#[test]
fn a_change_taken_back_by_a_block_waits_for_its_end() {
    for on_record in [true, false] {
        let mut h = mine();
        let (phone, laptop) = (
            ("ab".repeat(32), BOB.to_string()),
            ("cd".repeat(32), LAPTOP.to_string()),
        );
        let theirs = [phone.clone(), laptop.clone()];
        for id in ["gone", "kept"] {
            h.record(BOB, Direction::Outgoing, id, id, 1);
        }
        let edit = h.new_edit(BOB, "kept", "better");
        h.edit_local(BOB, &edit, "me");
        h.delete_message_for_everyone(BOB, "gone");
        let to = |mailbox: &str, id: &str| protocol_types::Envelope {
            to: protocol_types::IdentityHash::from_hex(mailbox).unwrap(),
            ciphertext: "sealed".into(),
            kind: protocol_types::PayloadKind::Message,
            msg_id: id.into(),
            expires_at: None,
            wake: protocol_types::WakeClass::None,
            raw_identifier: None,
        };
        for change in [Change::delete("gone"), edit.clone()] {
            let id = change.msg_id.clone().unwrap();
            let about = As {
                about: Some(&id),
                ..As::default()
            };
            let peer = Some(BOB);
            h.outbox_push_as(
                vec![to(&laptop.0, &format!("{id} to him"))],
                0,
                As { peer, ..about },
            );
            h.outbox_push_as(vec![to(&"ee".repeat(32), &format!("{id} to us"))], 0, about);
            if on_record {
                h.queue_change(PendingChange {
                    id: id.clone(),
                    convo: BOB.into(),
                    username: "bob".into(),
                    change,
                    sealed_for: theirs.to_vec(),
                    without: Vec::new(),
                    aside: None,
                });
            }
        }
        h.with_contact_mut("bob", |c| c.blocked = true);
        let untold = h.withdraw_from(BOB, "bob", &theirs);
        assert_eq!(untold, [Change::delete("gone"), edit.clone()]);
        let left = h.outbox_due(0).into_iter().map(|e| e.msg_id);
        assert_eq!(left.collect::<Vec<_>>(), ["gone to us", "kept to us"]);
        let mut h = reopened(&h);
        for (c, change) in h.pending_changes().iter().zip(&untold) {
            assert_eq!((&c.change, &c.without), (change, &vec![laptop.clone()]));
            assert_eq!(c.sealed_for, std::slice::from_ref(&phone));
        }
        assert_eq!(h.pending_changes().len(), 2);
        assert!(h.changes_wait_for(unix_now()).is_empty() && !h.change_waits_for(LAPTOP));
        h.with_contact_mut("bob", |c| c.blocked = false);
        assert!(h.change_waits_for(LAPTOP));
        assert_eq!(h.changes_wait_for(unix_now()), [LAPTOP, LAPTOP]);
    }
}

/// Bob is blocked while our picture waits for him: it is not marked as sent, and goes when he is
/// not blocked any more. So does that we have none by now.
#[test]
fn a_picture_a_block_takes_back_is_still_to_be_sent() {
    let bobs = ("dd".repeat(32), BOB.to_string());
    let mut h = History::new();
    h.pin_contact("bob", BOB, true);
    for picture in [Some("data:image/png;base64,iVBORw0KGgo="), None] {
        h.set_my_avatar(picture.map(str::to_string));
        assert!(h.profile_send_needed("bob"));
        for receipt in [true, false] {
            let envelope = protocol_types::Envelope {
                to: protocol_types::IdentityHash::from_hex(&bobs.0).unwrap(),
                ciphertext: "sealed".into(),
                kind: protocol_types::PayloadKind::Message,
                msg_id: "p".into(),
                expires_at: None,
                wake: protocol_types::WakeClass::None,
                raw_identifier: None,
            };
            let what = As {
                peer: Some(BOB),
                receipt,
                ..As::default()
            };
            h.outbox_push_as(vec![envelope], 0, what);
            h.mark_profile_sent("bob");
            h.with_contact_mut("bob", |c| c.blocked = true);
            h.withdraw_from(BOB, "bob", std::slice::from_ref(&bobs));
            assert!(h.outbox_is_empty() && !h.profile_send_needed("bob"));
            h.with_contact_mut("bob", |c| c.blocked = false);
            assert_eq!(h.profile_send_needed("bob"), !receipt, "{picture:?}");
        }
        h.mark_profile_sent("bob");
    }
}

/// Bob changes his username while one of his devices is still without an edit: it is asked for
/// under the name he has now.
#[test]
fn what_a_renamed_contact_is_still_to_be_told_goes_to_the_name_of_now() {
    let mut h = History::new();
    h.pin_contact("bob", BOB, true);
    h.pin_contact("carol", "carol-key", true);
    for (convo, username) in [(BOB, "bob"), ("carol-key", "carol")] {
        h.queue_change(PendingChange {
            id: username.into(),
            convo: convo.into(),
            username: username.into(),
            change: Change::edit("m", "better"),
            sealed_for: Vec::new(),
            without: Vec::new(),
            aside: None,
        });
    }
    assert!(h.rename_contact(BOB, "robert"));
    let names = |h: &History| -> Vec<String> {
        let its = h.pending_changes().iter();
        its.map(|c| c.username.clone()).collect()
    };
    assert_eq!(names(&h), ["robert", "carol"]);
    assert!(!h.rename_contact("carol-key", "robert"));
    assert_eq!(names(&h), ["robert", "carol"]);
}
