//! A sticker in the history: what is kept of it, what an edit makes of it, which pictures are
//! still needed, and the history as v0.1.73 opens it.

use super::*;
use crate::sticker::{FALLBACK, LABEL};
use std::sync::Arc;

const BOB: &str = "bob-key";
const GROUP: &str = "g1";

fn picture(seed: u8) -> Sticker {
    Sticker {
        w: 100,
        h: 80,
        webp: vec![seed; 40],
    }
}

fn from_bob(id: &str, sticker: Option<Sticker>) -> InboundEvent {
    InboundEvent::Message {
        sender_identity_key: BOB.into(),
        sender_username: "bob".into(),
        msg_id: id.into(),
        body: FALLBACK.into(),
        sent_at: 100,
        reply: None,
        expire_secs: None,
        forwarded: false,
        sticker,
    }
}

fn in_group(id: &str, sticker: Sticker) -> InboundEvent {
    InboundEvent::GroupMessage {
        sender_identity_key: BOB.into(),
        group_id: GROUP.into(),
        msg_id: id.into(),
        body: FALLBACK.into(),
        sent_at: 100,
        expire_secs: None,
        reply: None,
        forwarded: false,
        sticker: Some(sticker),
        after: None,
        epoch: None,
    }
}

fn history() -> History {
    let mut h = History::new();
    h.pin_contact("bob", BOB, false);
    h.groups.insert(
        GROUP.into(),
        GroupRecord {
            name: "Group".into(),
            members: vec![GroupMember {
                username: "bob".into(),
                identity_key: BOB.into(),
            }],
            ..Default::default()
        },
    );
    h
}

fn waiting(id: &str, group: bool, seed: u8) -> Unsent {
    Unsent {
        msg_id: id.into(),
        convo: if group { GROUP } else { BOB }.into(),
        username: "bob".into(),
        group,
        body: FALLBACK.into(),
        reply: None,
        attachment: None,
        forwarded: false,
        sticker: Some(picture(seed).reference()),
        picture: Some(Arc::new(picture(seed))),
        typed_at: 100,
        sealed: None,
        not_for: Vec::new(),
        epoch: None,
        failed: None,
        posts: Posts::default(),
    }
}

fn needed(h: &History) -> Vec<String> {
    let mut hashes: Vec<String> = h.sticker_pictures().iter().map(|s| s.to_string()).collect();
    hashes.sort();
    hashes
}

fn hashes(seeds: &[u8]) -> Vec<String> {
    let mut hashes: Vec<String> = seeds.iter().map(|s| picture(*s).reference().hash).collect();
    hashes.sort();
    hashes
}

#[test]
fn a_received_sticker_is_kept_by_reference() {
    let mut h = history();
    h.apply(&from_bob("m1", Some(picture(1))));
    h.apply(&in_group("g1", picture(2)));
    let m = h.message(BOB, "m1").unwrap();
    assert_eq!(m.sticker, Some(picture(1).reference()));
    assert_eq!((m.body.as_str(), m.text()), (FALLBACK, LABEL));
    assert_eq!(
        h.group_message(GROUP, "g1").unwrap().sticker,
        Some(picture(2).reference())
    );
    let kept = String::from_utf8(serde_json::to_vec(&h).unwrap()).unwrap();
    assert!(!kept.contains(&"AQEB".repeat(4)) && !kept.contains("1,1,1,1"));
    assert_eq!(needed(&h), hashes(&[1, 2]));
}

/// The same id again, with a picture: whatever has that id stays what it is — above all one of
/// ours, whose id its recipient knows.
#[test]
fn a_repeated_id_puts_no_picture_on_a_message() {
    let mut h = history();
    h.record(BOB, Direction::Outgoing, "ours", "hello", 90);
    h.apply(&from_bob("ours", Some(picture(1))));
    let m = h.message(BOB, "ours").unwrap();
    assert_eq!((m.text(), &m.sticker), ("hello", &None));
}

#[test]
fn words_put_in_its_place_replace_it() {
    let mut h = history();
    h.apply(&from_bob("m1", Some(picture(1))));
    h.apply(&in_group("g1", picture(2)));
    h.apply(&InboundEvent::MessageEdited {
        sender_identity_key: BOB.into(),
        sender_username: "bob".into(),
        msg_id: "m1".into(),
        body: "words".into(),
        at: None,
    });
    h.apply(&InboundEvent::GroupMessageEdited {
        sender_identity_key: BOB.into(),
        group_id: GROUP.into(),
        msg_id: "g1".into(),
        body: "words".into(),
        at: None,
    });
    assert_eq!(h.message(BOB, "m1").unwrap().text(), "words");
    assert_eq!(h.group_message(GROUP, "g1").unwrap().text(), "words");
    assert!(needed(&h).is_empty());
}

#[test]
fn one_on_its_way_needs_its_picture_until_nothing_does() {
    for group in [false, true] {
        let mut h = history();
        h.queue_unsent(waiting("m1", group, 1));
        assert_eq!(needed(&h), hashes(&[1]));
        assert!(!h.edit_unsealed("m1", "words"), "a sticker has no words");
        // Nobody to send it to: out as soon as it is sealed, and in its thread.
        let copies = SealedCopies {
            sent_at: 200,
            ..SealedCopies::none()
        };
        let out = h.seal_unsent("m1", "me", copies, 0);
        assert!(matches!(out, Some(Settled::Out(_))));
        let convo = if group { GROUP } else { BOB };
        let m = match group {
            true => h.group_message(convo, "m1"),
            false => h.message(convo, "m1"),
        };
        assert_eq!(m.unwrap().sticker, Some(picture(1).reference()));
        assert_eq!(needed(&h), hashes(&[1]));
        match group {
            true => h.delete_group_message(convo, "m1"),
            false => h.delete_message(convo, "m1"),
        }
        assert!(needed(&h).is_empty());
    }
}

/// Every way a message goes away: deleted by its sender, disappeared, its chat or group
/// deleted, cancelled before it went.
#[test]
fn a_picture_is_needed_only_as_long_as_a_message_shows_it() {
    let gone = |f: &dyn Fn(&mut History)| {
        let mut h = history();
        h.apply(&from_bob("m1", Some(picture(1))));
        h.apply(&from_bob("m2", Some(picture(1))));
        h.apply(&in_group("g1", picture(2)));
        h.queue_unsent(waiting("m3", false, 3));
        f(&mut h);
        needed(&h)
    };
    let delete = |id: &str| InboundEvent::MessageDeleted {
        sender_identity_key: BOB.into(),
        sender_username: "bob".into(),
        msg_id: id.into(),
    };
    assert_eq!(gone(&|_| ()), hashes(&[1, 2, 3]));
    // Another message shows the same one.
    assert_eq!(gone(&|h| h.apply(&delete("m1"))), hashes(&[1, 2, 3]));
    assert_eq!(
        gone(&|h| {
            h.apply(&delete("m1"));
            h.apply(&delete("m2"));
        }),
        hashes(&[2, 3])
    );
    assert_eq!(gone(&|h| h.delete_conversation(BOB)), hashes(&[2]));
    assert_eq!(gone(&|h| h.delete_group(GROUP)), hashes(&[1, 3]));
    assert_eq!(
        gone(&|h| {
            h.cancel_unsent("m3");
        }),
        hashes(&[1, 2])
    );
    let mut h = history();
    h.set_timer(BOB, Some(60));
    h.apply(&from_bob("m1", Some(picture(1))));
    h.reap(100 + 61);
    assert!(needed(&h).is_empty());
}

/// From a sender the group does not list yet: held, with its picture needed, and shown once
/// the group lists them.
#[test]
fn one_held_back_in_a_group_keeps_its_picture() {
    let mut h = history();
    h.groups.get_mut(GROUP).unwrap().members.clear();
    h.apply_at(&in_group("g1", picture(2)), 100);
    assert!(h.group_message(GROUP, "g1").is_none());
    assert_eq!(needed(&h), hashes(&[2]));
    h.groups.get_mut(GROUP).unwrap().members.push(GroupMember {
        username: "bob".into(),
        identity_key: BOB.into(),
    });
    let sealed = h.seal(&[3; 32]);
    let mut h = History::open(&[3; 32], &sealed);
    h.release_after_epoch(GROUP, Some(&[]), 110);
    assert_eq!(
        h.group_message(GROUP, "g1").unwrap().sticker,
        Some(picture(2).reference())
    );
    assert_eq!(needed(&h), hashes(&[2]));
}

/// What was done to one that is held back waits behind it, and is done to it.
#[test]
fn one_held_back_in_a_group_is_edited_or_deleted_like_any_other() {
    let of = |id: &str, body: Option<&str>| match body {
        Some(body) => InboundEvent::GroupMessageEdited {
            sender_identity_key: BOB.into(),
            group_id: GROUP.into(),
            msg_id: id.into(),
            body: body.into(),
            at: None,
        },
        None => InboundEvent::GroupMessageDeleted {
            sender_identity_key: BOB.into(),
            group_id: GROUP.into(),
            msg_id: id.into(),
        },
    };
    let mut h = history();
    let bob = std::mem::take(&mut h.groups.get_mut(GROUP).unwrap().members);
    // One of the group's own that somebody not in it gives a picture to.
    h.record_group_message(GROUP, "me", "ours", "hello", 90, None, None);
    for event in [
        in_group("g1", picture(1)),
        in_group("g2", picture(2)),
        in_group("ours", picture(3)),
        of("g1", Some("words")),
        of("g2", None),
    ] {
        h.apply_at(&event, 100);
    }
    h.groups.get_mut(GROUP).unwrap().members = bob;
    h.release_after_epoch(GROUP, Some(&[]), 110);
    assert_eq!(h.group_message(GROUP, "g1").unwrap().text(), "words");
    assert!(h.group_message(GROUP, "g2").is_none());
    let ours = h.group_message(GROUP, "ours").unwrap();
    assert_eq!((ours.text(), &ours.sticker), ("hello", &None));
    assert!(needed(&h).is_empty());
}

/// On another of the sender's own devices, whichever comes first: the sticker sent on the
/// phone, or its deletion there.
#[test]
fn a_sticker_deleted_on_our_other_device_is_gone_here() {
    let phone = "my-phone";
    let device = |id: &str, key: &str| RosterDevice {
        device_id: id.into(),
        identity_key: key.into(),
        signing_key: String::new(),
    };
    let sent = InboundEvent::SelfSentText {
        sender_identity_key: phone.into(),
        peer_key: BOB.into(),
        peer_username: "bob".into(),
        msg_id: "m1".into(),
        body: FALLBACK.into(),
        sent_at: 100,
        reply: None,
        expire_secs: None,
        forwarded: false,
        sticker: Some(picture(1)),
        after: None,
    };
    let deleted = InboundEvent::SelfChanged {
        sender_identity_key: phone.into(),
        peer_key: BOB.into(),
        change: Change::delete("m1"),
        theirs: false,
    };
    for sent_first in [true, false] {
        let mut h = history();
        h.set_self_device("ab", false);
        let ours = vec![device("0", "me"), device("ee", phone)];
        h.set_self_primary_key("me");
        h.pin_roster("me", 0, 1, "me", ours).unwrap();
        if sent_first {
            h.apply(&sent);
            assert_eq!(needed(&h), hashes(&[1]));
        }
        h.apply(&deleted);
        h.apply(&sent);
        assert!(h.messages(BOB).is_empty(), "sent first: {sent_first}");
        assert!(needed(&h).is_empty());
    }
}

/// An edit that is here before the sticker it is of: the words are what it says.
#[test]
fn an_edit_that_came_first_replaces_it_too() {
    let mut h = history();
    h.apply(&InboundEvent::MessageEdited {
        sender_identity_key: BOB.into(),
        sender_username: "bob".into(),
        msg_id: "m1".into(),
        body: "words".into(),
        at: None,
    });
    h.apply(&from_bob("m1", Some(picture(1))));
    let m = h.message(BOB, "m1").unwrap();
    assert_eq!((m.text(), &m.sticker), ("words", &None));
    assert!(needed(&h).is_empty());
}

/// A message and one on its way as v0.1.73 keeps them. **Frozen: it stands for the
/// installed clients**, which open a history written here and write one that opens here.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct MessageV0173 {
    msg_id: String,
    direction: Direction,
    body: String,
    sent_at: u64,
    #[serde(default)]
    received_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    from_device: Option<String>,
    delete_at: Option<u64>,
    #[serde(default)]
    attachment: Option<crate::AttachmentRef>,
    #[serde(default)]
    sender: Option<String>,
    #[serde(default)]
    status: DeliveryStatus,
    #[serde(default)]
    seen_receipted: bool,
    #[serde(default)]
    edited: bool,
    #[serde(default)]
    reply: Option<crate::ReplyRef>,
    #[serde(default)]
    reactions: Vec<Reaction>,
    #[serde(default)]
    system: bool,
    #[serde(default)]
    pinned: bool,
    #[serde(default)]
    forwarded: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct UnsentV0173 {
    msg_id: String,
    convo: String,
    #[serde(default)]
    username: String,
    #[serde(default)]
    group: bool,
    body: String,
    #[serde(default)]
    reply: Option<crate::ReplyRef>,
    #[serde(default)]
    attachment: Option<crate::AttachmentRef>,
    #[serde(default)]
    forwarded: bool,
    typed_at: u64,
    #[serde(default)]
    sealed: Option<Sealed>,
    #[serde(default)]
    failed: Option<String>,
}

#[test]
fn v0_1_73_opens_a_history_with_stickers_and_shows_the_words() {
    let mut h = history();
    h.apply(&from_bob("m1", Some(picture(1))));
    let written = serde_json::to_string(h.message(BOB, "m1").unwrap()).unwrap();
    let old: MessageV0173 = serde_json::from_str(&written).expect("v0.1.73 reads it");
    assert_eq!(old.body, FALLBACK);
    // Once that version has written it, it is those words here too.
    let back: StoredMessage =
        serde_json::from_str(&serde_json::to_string(&old).unwrap()).expect("reads back");
    assert_eq!((back.text(), &back.sticker), (FALLBACK, &None));

    let written = serde_json::to_string(&waiting("m2", false, 2)).unwrap();
    let old: UnsentV0173 = serde_json::from_str(&written).expect("v0.1.73 reads it");
    assert_eq!(old.body, FALLBACK);

    // A message without one comes back from v0.1.73 as it was. (Not in the same bytes: that
    // version also writes down what a message does not have.)
    h.record(BOB, Direction::Outgoing, "m3", "hello", 100);
    let plain = h.message(BOB, "m3").unwrap();
    let written = serde_json::to_string(plain).unwrap();
    assert!(!written.contains("sticker"));
    let old: MessageV0173 = serde_json::from_str(&written).unwrap();
    let back = serde_json::to_string(&old).unwrap();
    assert_eq!(
        &serde_json::from_str::<StoredMessage>(&back).unwrap(),
        plain
    );
}

/// The history handed to a linked device names the pictures and does not carry them.
#[test]
fn a_linked_device_gets_the_messages() {
    let mut h = history();
    h.apply(&from_bob("m1", Some(picture(1))));
    let there = History::import_plaintext(&h.export_plaintext()).unwrap();
    let m = there.message(BOB, "m1").unwrap();
    assert_eq!(m.sticker, Some(picture(1).reference()));
}
