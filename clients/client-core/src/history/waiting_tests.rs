//! What waits for a name to be looked up: on the disk as it came, bounded, and not for ever.

use super::waiting::{IN_ALL, KEEP_SECS, PER_NAME};
use super::*;
use crate::callstate::CallTerminalReason;
use crate::{AttachmentRef, ReplyRef};

const KEY: [u8; 32] = [3; 32];

fn reopened(h: &History) -> History {
    History::open(&KEY, &h.seal(&KEY))
}

fn text(device: &str, id: &str, body: &str) -> InboundEvent {
    InboundEvent::Message {
        sender_identity_key: device.into(),
        sender_username: "carol".into(),
        msg_id: id.into(),
        body: body.into(),
        sent_at: 7,
        reply: Some(ReplyRef {
            msg_id: "before".into(),
            preview: "what was said".into(),
        }),
        expire_secs: Some(60),
        forwarded: true,
        sticker: None,
    }
}

fn attachment() -> AttachmentRef {
    AttachmentRef {
        blob_id: "blob".into(),
        key: "key".into(),
        filename: "a.png".into(),
        size: 10,
        content_hash: "hash".into(),
        ts: 9,
        voice: true,
        duration_secs: 3,
        caption: Some("look".into()),
        peaks: vec![1, 2],
        px: Some((640, 480)),
        reply: None,
    }
}

/// One of every kind that waits, with something in every field; those that carry the key of a
/// call's room last.
fn one_of_each() -> (Vec<InboundEvent>, Vec<InboundEvent>) {
    let (key, name) = (|| "device".to_string(), || "carol".to_string());
    let (peer, after) = (|| "peer".to_string(), || Some("before".to_string()));
    let reply = || {
        Some(ReplyRef {
            msg_id: "r".into(),
            preview: "p".into(),
        })
    };
    let upto = history_upto();
    let kept = vec![
        text("device", "m1", "hello"),
        InboundEvent::Attachment {
            sender_identity_key: key(),
            sender_username: name(),
            msg_id: "m2".into(),
            attachment: attachment(),
            sent_at: attachment().ts,
            expire_secs: Some(0),
            forwarded: true,
        },
        InboundEvent::Knock {
            sender_identity_key: key(),
            sender_username: name(),
        },
        InboundEvent::MessageEdited {
            sender_identity_key: key(),
            sender_username: name(),
            msg_id: "m1".into(),
            body: "hello, edited".into(),
            at: Some(1_700_000_000_123),
        },
        InboundEvent::MessageDeleted {
            sender_identity_key: key(),
            sender_username: name(),
            msg_id: "m1".into(),
        },
        InboundEvent::ChatDeleted {
            sender_identity_key: key(),
            sender_username: name(),
            upto: Some(upto.clone()),
        },
        InboundEvent::SelfSentText {
            sender_identity_key: key(),
            peer_key: peer(),
            peer_username: name(),
            msg_id: "s1".into(),
            body: "ours".into(),
            sent_at: 11,
            reply: reply(),
            expire_secs: Some(5),
            forwarded: true,
            sticker: None,
            after: after(),
        },
        InboundEvent::SelfSentFile {
            sender_identity_key: key(),
            peer_key: peer(),
            peer_username: name(),
            msg_id: "s2".into(),
            attachment: attachment(),
            expire_secs: Some(5),
            forwarded: true,
            after: after(),
        },
        InboundEvent::SelfChanged {
            sender_identity_key: key(),
            peer_key: peer(),
            change: Change::delete_conversation(Some(upto)),
            theirs: true,
        },
        InboundEvent::SelfReadSeen {
            sender_identity_key: key(),
            peer_key: peer(),
            ids: vec!["a".into(), "b".into()],
        },
        InboundEvent::SelfReaction {
            sender_identity_key: key(),
            peer_key: peer(),
            target_msg_id: "s1".into(),
            emoji: "👍".into(),
            add: true,
        },
        InboundEvent::SelfTimerUpdate {
            sender_identity_key: key(),
            peer_key: peer(),
            disappearing_secs: Some(3600),
            set: None,
        },
        InboundEvent::SelfMessagePinned {
            sender_identity_key: key(),
            peer_key: peer(),
            msg_id: "s1".into(),
            pin: true,
        },
        InboundEvent::SelfProfileUpdate {
            sender_identity_key: key(),
            avatar: Some("data:image/png;base64,AA==".into()),
            set: None,
        },
        InboundEvent::ForwardedIncoming {
            sender_identity_key: key(),
            from_key: peer(),
            from_username: name(),
            msg_id: "f1".into(),
            body: "theirs".into(),
            sent_at: 12,
            reply: reply(),
            attachment: Some(attachment()),
            expire_secs: Some(5),
            sticker: None,
        },
        InboundEvent::SelfCallTerminalV2 {
            sender_identity_key: key(),
            call_instance_id: "c".into(),
            offer_id: "o".into(),
            reason: CallTerminalReason::AnsweredElsewhere,
            actor_device_id: "d".into(),
            expires_at: 99,
        },
        InboundEvent::CallTerminalV2 {
            sender_identity_key: key(),
            sender_username: name(),
            call_instance_id: "c".into(),
            offer_id: "o".into(),
            reason: CallTerminalReason::CallerCancelled,
            actor_device_id: "d".into(),
            expires_at: 99,
        },
        InboundEvent::GroupCallTerminalV2 {
            sender_identity_key: key(),
            group_id: "g".into(),
            call_instance_id: "c".into(),
            ring_id: "r".into(),
            reason: CallTerminalReason::DeclinedHere,
            actor_device_id: "d".into(),
            coordinator_username: name(),
            coordinator_identity_key: key(),
            coordinator_device_id: "0".into(),
            expires_at: 99,
            moved_to: "another call".into(),
        },
    ];
    let offers = vec![
        InboundEvent::CallOfferedV2 {
            sender_identity_key: key(),
            sender_username: name(),
            call_instance_id: "c".into(),
            offer_id: "o".into(),
            call_id: "room".into(),
            key_b64: "the room's key".into(),
            created_at: 1,
            ring_expires_at: 2,
            expires_at: 3,
            caller_device_id: "d".into(),
            reply_to_mailbox: "m".into(),
            caps: vec!["x".into()],
            resume_of: "old".into(),
        },
        InboundEvent::GroupCallOfferedV2 {
            sender_identity_key: key(),
            sender_username: name(),
            group_id: "g".into(),
            call_instance_id: "c".into(),
            ring_id: "r".into(),
            offer_id: "o".into(),
            call_id: "room".into(),
            key_b64: "the room's key".into(),
            created_at: 1,
            ring_expires_at: 2,
            expires_at: 3,
            caller_device_id: "d".into(),
            coordinator_username: name(),
            coordinator_identity_key: key(),
            coordinator_device_id: "0".into(),
            coordinator_reply_to_mailbox: "m".into(),
            resume: true,
            caps: vec!["x".into()],
        },
    ];
    (kept, offers)
}

fn history_upto() -> Upto {
    Upto {
        sent: vec!["a".into()],
        got: vec!["b".into()],
        at: 5,
    }
}

fn said(events: &[InboundEvent]) -> Vec<String> {
    events.iter().map(|e| format!("{e:?}")).collect()
}

fn waiting(h: &History, name: &str) -> Vec<String> {
    h.waiting_for(name)
        .map(|w| format!("{:?}", w.event()))
        .collect()
}

/// Whatever waits is there again after a restart, the very same and in its order, but for a
/// call's offer: that has a key in it.
#[test]
fn what_waits_is_kept_as_it_came() {
    let (kept, offers) = one_of_each();
    let mut h = History::new();
    // An offer in the middle of it.
    let (first, last) = kept.split_at(4);
    let all: Vec<InboundEvent> = [first, &offers, last].concat();
    for e in &all {
        assert!(e.attribution_claim().is_some() || e.is_own_copy(), "{e:?}");
        assert_eq!(h.wait_for("carol", e, 50), 0);
    }
    assert_eq!(waiting(&h, "carol"), said(&all));
    let sealed = serde_json::to_string(&h).unwrap();
    assert!(!sealed.contains("the room's key"));
    let mut h = reopened(&h);
    assert_eq!(waiting(&h, "carol"), said(&kept));
    let taken = h.take_waiting("carol");
    assert_eq!(taken[0].since(), 50);
    assert!(h.names_waited_for().is_empty());
    assert!(!serde_json::to_string(&h).unwrap().contains("waiting"));
}

/// Nothing but offers: nothing is written.
#[test]
fn a_call_that_waits_leaves_nothing_on_the_disk() {
    let mut h = History::new();
    for offer in one_of_each().1 {
        h.wait_for("carol", &offer, 5);
    }
    assert_eq!(h.waiting_for("carol").count(), 2);
    assert!(!serde_json::to_string(&h).unwrap().contains("waiting"));
}

/// What nothing says the sender of does not wait here.
#[test]
fn a_kind_that_never_waits_is_not_kept() {
    let mut h = History::new();
    let typing = InboundEvent::Typing {
        sender_identity_key: "device".into(),
        typing: true,
    };
    assert_eq!(h.wait_for("carol", &typing, 5), 0);
    assert!(h.names_waited_for().is_empty());
}

/// A kind that only a later version knows is passed over, and costs nothing else.
#[test]
fn what_a_later_version_kept_does_not_keep_the_history_from_opening() {
    let mut h = History::new();
    h.record("bob", Direction::Incoming, "id", "hi", 5);
    h.wait_for("carol", &text("device", "m1", "one"), 5);
    let mut json = serde_json::to_value(&h).unwrap();
    let list = json["waiting"].as_array_mut().unwrap();
    let mut other = list[0].clone();
    other["payload"]["t"] = "something_new".into();
    list.insert(0, other);
    list.insert(0, 5.into());
    let h: History = serde_json::from_value(json).unwrap();
    assert!(h.message("bob", "id").is_some());
    assert_eq!(h.waiting_for("carol").count(), 1);
}

/// A second copy of a message that waits is one that was opened here, however much came since.
#[test]
fn a_repeat_of_what_waits_is_known() {
    let mut h = History::new();
    h.wait_for("carol", &text("device", "m1", "one"), 5);
    assert!(h.has_opened("m1") && !h.has_opened("m2") && !h.has_opened(""));
}

/// It is this device's to look up: nothing of it goes to another one with the history.
#[test]
fn what_waits_stays_on_this_device() {
    let mut h = History::new();
    h.wait_for("carol", &text("device", "m1", "one"), 5);
    let theirs = History::import_plaintext(&h.export_plaintext()).unwrap();
    assert!(theirs.names_waited_for().is_empty());
}

/// A sticker waits by the name of its picture, which stays for as long.
#[test]
fn a_sticker_waits_without_its_picture() {
    let picture = Sticker {
        w: 3,
        h: 4,
        webp: vec![7; 5000],
    };
    let mut sticker = text("device", "m1", "fallback");
    *sticker.sticker_mut().unwrap() = Some(picture.clone());
    let mut h = History::new();
    h.wait_for("carol", &sticker, 5);
    assert!(serde_json::to_vec(&h).unwrap().len() < 2000);
    let mut h = reopened(&h);
    let hash = picture.reference().hash;
    assert!(h.sticker_pictures().contains(hash.as_str()));
    let taken = h.take_waiting("carol").remove(0);
    assert_eq!(taken.sticker(), Some(&picture.reference()));
    assert!(matches!(
        taken.event(),
        InboundEvent::Message { sticker: None, .. }
    ));
    assert!(h.sticker_pictures().is_empty());
}

/// Two names; what is put back goes on in its order, ahead of what came since.
#[test]
fn what_is_put_back_keeps_its_place() {
    let mut h = History::new();
    for (name, id) in [("carol", "1"), ("dave", "2"), ("carol", "3")] {
        h.wait_for(name, &text(name, id, id), 5);
    }
    let taken = h.take_waiting("carol");
    assert_eq!(h.names_waited_for(), ["dave"]);
    h.wait_for("carol", &text("carol", "4", "4"), 5);
    assert_eq!(h.wait_on(taken, true, 6), 0);
    let ids = |name: &str| -> Vec<String> {
        let all = h.waiting_for(name).map(|w| w.event());
        all.map(|e| match e {
            InboundEvent::Message { msg_id, .. } => msg_id,
            _ => panic!(),
        })
        .collect()
    };
    assert_eq!(ids("carol"), ["1", "3", "4"]);
    assert_eq!(ids("dave"), ["2"]);
}

/// Time alone ends nothing, nor does a relay that cannot be asked. One that answers and does not
/// know the name ends what has waited for a month, and nothing younger.
#[test]
fn it_is_given_up_only_by_an_answer() {
    let mut h = History::new();
    h.wait_for("carol", &text("device", "old", "old"), 100);
    h.wait_for("carol", &text("device", "new", "new"), 200);
    let mut h = reopened(&h);
    assert_eq!(h.waiting_for("carol").count(), 2);
    for (answered, at, gone) in [(false, 1000, 0), (true, 100, 0), (true, 101, 1)] {
        let taken = h.take_waiting("carol");
        assert_eq!(h.wait_on(taken, answered, at + KEEP_SECS), gone);
    }
    assert!(h.has_opened("new") && !h.has_opened("old"));
}

/// A message that was to disappear does, whether anybody could be asked about it or not.
#[test]
fn a_message_that_waits_disappears_in_time() {
    let mut h = History::new();
    let mut lasting = text("device", "lasting", "stays");
    if let InboundEvent::Message { expire_secs, .. } = &mut lasting {
        *expire_secs = Some(0);
    }
    for e in [&text("device", "short", "a minute from 7"), &lasting] {
        h.wait_for("carol", e, 10);
    }
    assert_eq!(h.reap(66), 0);
    assert_eq!(h.reap(67), 1);
    assert!(h.has_opened("lasting") && !h.has_opened("short"));
}

/// Somebody floods a name known here: it takes the room there is for one name and no more, at
/// the cost of what they sent themselves, and not of the few messages of the contact's own new
/// device, nor of what waits for others.
#[test]
fn a_flood_is_bounded_and_costs_only_its_sender() {
    let mut h = History::new();
    h.wait_for("carol", &text("laptop", "hers", "hers"), 5);
    h.wait_for("dave", &text("tablet", "his", "his"), 5);
    let long = "x".repeat(30_000);
    let mut given_up = 0;
    for n in 0..200 {
        given_up += h.wait_for("carol", &text("mallory", &format!("m{n}"), &long), 6);
    }
    assert!(given_up > 100, "{given_up}");
    let room = |h: &History| serde_json::to_vec(h).unwrap().len();
    assert!(room(&h) <= PER_NAME + 2000);
    assert!(room(&h) > PER_NAME - 80_000, "there was room for more");
    assert!(h.has_opened("hers") && h.has_opened("his") && h.has_opened("m199"));
    // …and the same under as many names as they like.
    for n in 0..1000 {
        let name = format!("name {}", n % 25);
        h.wait_for(&name, &text("mallory", &format!("n{n}"), &long), 7);
    }
    assert!(room(&h) <= IN_ALL + 2000);
    assert!(h.has_opened("hers") && h.has_opened("his"));
}

/// The pictures of stickers count.
#[test]
fn stickers_count_with_their_pictures() {
    let mut h = History::new();
    for n in 0..200u8 {
        let mut sticker = text("mallory", &format!("s{n}"), "fallback");
        *sticker.sticker_mut().unwrap() = Some(Sticker {
            w: 3,
            h: 4,
            webp: vec![n; 100],
        });
        h.wait_for("carol", &sticker, 5);
    }
    let waiting = h.waiting_for("carol").count();
    assert!((50..=PER_NAME / 24_000).contains(&waiting), "{waiting}");
}

/// A weekend of a contact's new laptop fits.
#[test]
fn a_backlog_fits() {
    let mut h = History::new();
    for n in 0..3000 {
        let body = format!("a message of an ordinary length, number {n}, and then some more");
        assert_eq!(
            h.wait_for("carol", &text("laptop", &format!("{n:032}"), &body), 5),
            0
        );
    }
}
