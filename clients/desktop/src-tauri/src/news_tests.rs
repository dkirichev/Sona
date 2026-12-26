//! What a `sync` names: only what cannot have changed anything else.

use super::*;
use crate::call::group_test_mesh::group;

/// Bob is a contact, Carol is not; we have a group, and two devices.
fn history() -> (History, String, String) {
    let g = group(30);
    let mut h = History::new();
    h.adopt_group_epoch(&g.epoch);
    h.pin_contact("bob", "bob-key", true);
    let ours = ["our-primary", "our-laptop"].map(|key| client_core::history::RosterDevice {
        device_id: key.into(),
        identity_key: key.into(),
        signing_key: String::new(),
    });
    h.pin_roster("me", 0, 1, "our-primary", ours.to_vec())
        .unwrap();
    h.set_self_primary_key("our-primary");
    let member = h.group(&g.group_id).unwrap().members[0]
        .identity_key
        .clone();
    (h, g.group_id, member)
}

fn text(from: &str, name: &str) -> InboundEvent {
    InboundEvent::Message {
        sender_identity_key: from.into(),
        sender_username: name.into(),
        msg_id: "m".into(),
        body: "hi".into(),
        sent_at: 1,
        reply: None,
        expire_secs: None,
        forwarded: false,
        sticker: None,
    }
}

fn read(device: &str, peer: &str) -> InboundEvent {
    InboundEvent::SelfReadSeen {
        sender_identity_key: device.into(),
        peer_key: peer.into(),
        ids: vec!["m".into()],
    }
}

#[test]
fn a_contacts_message_is_about_their_conversation() {
    let (h, group, member) = history();
    let about = |event: &InboundEvent| News::from_event(&h, event);
    assert_eq!(about(&text("bob-key", "bob")), News::of("bob-key"));
    // A receipt says no name.
    let receipt = InboundEvent::Receipt {
        sender_identity_key: "bob-key".into(),
        ids: vec!["m".into()],
        seen: true,
    };
    assert_eq!(about(&receipt), News::of("bob-key"));
    assert_eq!(about(&read("our-laptop", "bob-key")), News::of("bob-key"));
    let in_group = |from: &str| InboundEvent::GroupMessage {
        sender_identity_key: from.into(),
        group_id: group.clone(),
        msg_id: "m".into(),
        body: "hi".into(),
        sent_at: 1,
        expire_secs: None,
        reply: None,
        forwarded: false,
        after: None,
        epoch: None,
        sticker: None,
    };
    assert_eq!(about(&in_group(&member)), News::of(&group));
    assert_eq!(about(&in_group("nobody")), News::Anything);
}

#[test]
fn what_may_reach_further_names_nobody() {
    let (h, ..) = history();
    let about = |event: &InboundEvent| News::from_event(&h, event);
    // A stranger: a request, or a new contact. A contact who goes by another name now: it is
    // shown wherever they write. A device that is not ours.
    assert_eq!(about(&text("carol-key", "carol")), News::Anything);
    assert_eq!(about(&text("bob-key", "robert")), News::Anything);
    assert_eq!(about(&read("bob-key", "bob-key")), News::Anything);
    assert_eq!(about(&read("our-laptop", "carol-key")), News::Anything);
    let renamed = InboundEvent::Renamed {
        sender_identity_key: "bob-key".into(),
        new_username: "robert".into(),
    };
    assert_eq!(about(&renamed), News::Anything);
}

#[test]
fn a_typing_signal_is_no_news_and_more_than_one_thing_is_all_of_them() {
    let (h, ..) = history();
    let typing = InboundEvent::Typing {
        sender_identity_key: "bob-key".into(),
        typing: true,
    };
    let mut news = News::from_event(&h, &typing);
    assert_eq!(news, News::In(BTreeSet::new()));
    news.add(News::of("bob-key"));
    news.add(News::of("a-group"));
    let both = ["a-group", "bob-key"].map(String::from);
    assert_eq!(news, News::In(BTreeSet::from(both)));
    news.add(News::Anything);
    news.add(News::of("bob-key"));
    assert_eq!(news, News::Anything);
}

/// What our other device read in a group, or heard of what it sent, is about that alone.
#[test]
fn what_our_other_device_saw_is_about_that_conversation() {
    use client_core::history::{Delivered, OwnNews};
    let (h, group, _) = history();
    let about = |event: &InboundEvent| News::from_event(&h, event);
    assert_eq!(about(&read("our-laptop", &group)), News::of(&group));
    assert_eq!(about(&read("bob-key", &group)), News::Anything);
    let heard = |device: &str, convos: &[&str], ask: bool| {
        let one = |convo: &&str| Delivered {
            convo: convo.to_string(),
            ids: vec!["m".into()],
        };
        about(&InboundEvent::SelfNews {
            sender_identity_key: device.into(),
            news: OwnNews {
                delivered: convos.iter().map(one).collect(),
                ask,
                ..Default::default()
            },
        })
    };
    assert_eq!(
        heard("our-laptop", &["bob-key"], false),
        News::of("bob-key")
    );
    let with_a_stranger = ["bob-key", "carol-key"];
    assert_eq!(heard("our-laptop", &with_a_stranger, false), News::Anything);
    assert_eq!(heard("our-laptop", &["bob-key"], true), News::Anything);
    assert_eq!(heard("bob-key", &["bob-key"], false), News::Anything);
}
