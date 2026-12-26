//! What the user sets on one device stands on all of them (`history::own_settings`).

use super::changes_tests::*;
use super::*;

/// This device's id, and that of our phone ([`mine`]).
const LAPTOP_ID: &str = "ab";
const PHONE_ID: &str = "ee";
const G: &str = "group";

fn set_at(set: OwnSetting, at: u64, by: &str) -> SetAt {
    SetAt {
        set,
        at,
        by: by.into(),
    }
}

fn news(from: &str, news: OwnNews) -> InboundEvent {
    InboundEvent::SelfNews {
        sender_identity_key: from.into(),
        news,
    }
}

/// `set` as our device `from` tells of it.
fn heard(from: &str, set: Vec<SetAt>) -> InboundEvent {
    news(
        from,
        OwnNews {
            set,
            ..Default::default()
        },
    )
}

fn asked(from: &str) -> InboundEvent {
    news(
        from,
        OwnNews {
            ask: true,
            ..Default::default()
        },
    )
}

fn nickname(name: &str) -> OwnSetting {
    OwnSetting::Nickname {
        of: BOB.into(),
        name: Some(name.into()),
    }
}

fn muted(of: &str) -> OwnSetting {
    OwnSetting::Muted {
        of: of.into(),
        until: Some(u64::MAX),
    }
}

fn contact(on: bool, of: &str, name: &str, upto: Option<Upto>) -> OwnSetting {
    OwnSetting::Contact {
        of: of.into(),
        on,
        name: name.into(),
        upto,
    }
}

fn bob(h: &History) -> &ContactPin {
    &h.contacts["bob"]
}

/// All there is to it, as it is written down.
fn kept(it: &impl Serialize) -> serde_json::Value {
    serde_json::to_value(it).unwrap()
}

fn known_as(h: &History) -> Option<&str> {
    bob(h).nickname.as_deref()
}

/// What our other devices are to be told is set: as they would hear it from `from`.
fn to_tell(h: &History, from: &str) -> InboundEvent {
    let slots = h.note_news().iter().flat_map(|n| &n.set);
    heard(from, slots.filter_map(|s| h.setting(s)).cloned().collect())
}

/// Our phone, with the same contact.
fn phone() -> History {
    let mut h = History::new();
    h.set_self_device(PHONE_ID, false);
    h.set_self_primary_key("me");
    let ours = vec![device("0", "me"), device("ab", "my-laptop")];
    h.pin_roster("me", 0, 1, "me", ours).unwrap();
    h.pin_contact("bob", BOB, false);
    h
}

fn group(name: &str) -> GroupRecord {
    GroupRecord {
        name: name.into(),
        ..Default::default()
    }
}

fn ids(h: &History, convo: &str) -> Vec<String> {
    let messages = h.messages(convo).iter();
    messages.map(|m| m.msg_id.clone()).collect()
}

/// Everything there is to set for a contact goes to the other device, and stands there.
#[test]
fn what_is_set_for_a_contact_here_is_set_there() {
    let (mut laptop, mut phone) = (mine(), phone());
    let all = |c: &mut ContactPin| {
        c.nickname = Some("Bobby".into());
        c.muted_until = Some(77);
        c.pinned = true;
        c.archived = true;
        c.unread = true;
        c.blocked = true;
        c.verified = true;
    };
    assert!(laptop.set_for_contact("bob", all));
    assert!(!laptop.set_for_contact("nobody", all));
    // One word to our others, however much was set.
    assert_eq!(laptop.note_news().len(), 1);
    assert_eq!(laptop.note_news()[0].set.len(), 7);
    phone.apply(&to_tell(&laptop, "my-laptop"));
    assert_eq!(kept(bob(&phone)), kept(bob(&laptop)));
    assert_eq!(phone.take_adopted().len(), 7);
    assert!(phone.take_adopted().is_empty());
    // It is not told on: every device is told by the one it was set on.
    assert!(phone.note_news().is_empty());

    // What did not change is not said.
    laptop.set_for_contact("bob", |c| c.pinned = true);
    assert_eq!(laptop.note_news()[0].set.len(), 7);
    let none = |_: &mut ContactPin| {};
    laptop.set_for_contact("bob", none);
    assert_eq!(laptop.note_news()[0].set.len(), 7);
}

#[test]
fn what_is_set_for_a_group_here_is_set_there() {
    let (mut laptop, mut phone) = (mine(), phone());
    laptop.groups.insert(G.into(), group("walks"));
    phone.groups.insert(G.into(), group("walks"));
    laptop.set_for_group(G, |g| {
        g.muted_until = Some(5);
        g.pinned = true;
        g.archived = true;
        g.unread = true;
    });
    phone.apply(&to_tell(&laptop, "my-laptop"));
    assert_eq!(kept(&phone.groups[G]), kept(&laptop.groups[G]));
}

/// Two devices set the same thing without having heard of each other: both end with the later
/// one, whatever reaches them in which order, once or again.
#[test]
fn of_two_the_later_one_stands_on_both() {
    let early = set_at(nickname("early"), 1_000, PHONE_ID);
    let late = set_at(nickname("late"), 2_000, LAPTOP_ID);
    for order in [[&early, &late], [&late, &early]] {
        let mut h = mine();
        for it in [order[0], order[1], order[0], order[1]] {
            h.apply(&heard(PHONE, vec![it.clone()]));
            h = reopened(&h);
        }
        assert_eq!(known_as(&h), Some("late"));
    }
    // At the same moment one of them does, the same one everywhere.
    let one = set_at(nickname("one"), 1_000, LAPTOP_ID);
    let other = set_at(nickname("other"), 1_000, PHONE_ID);
    for order in [[&one, &other], [&other, &one]] {
        let mut h = mine();
        for it in order {
            h.apply(&heard(PHONE, vec![it.clone()]));
        }
        assert_eq!(known_as(&h), Some("other"));
    }
}

/// What is set with something else in view replaces it, though this device's clock is behind.
#[test]
fn a_change_made_here_is_later_than_what_it_replaces() {
    let mut h = mine();
    let ahead = u64::MAX / 2;
    h.apply(&heard(
        PHONE,
        vec![set_at(nickname("theirs"), ahead, PHONE_ID)],
    ));
    h.set_for_contact("bob", |c| c.nickname = Some("mine".into()));
    let mut phone = phone();
    phone.apply(&heard(
        "my-laptop",
        vec![set_at(nickname("theirs"), ahead, PHONE_ID)],
    ));
    phone.apply(&to_tell(&h, "my-laptop"));
    assert_eq!(known_as(&phone), Some("mine"));
}

/// Nobody but our own devices sets anything here.
#[test]
fn only_our_own_devices_set_anything() {
    let mut h = mine();
    for from in [BOB, "somebody"] {
        let block = OwnSetting::Blocked {
            of: BOB.into(),
            on: true,
            name: None,
        };
        let all = vec![
            set_at(nickname("x"), 9, PHONE_ID),
            set_at(block, 9, PHONE_ID),
            set_at(contact(false, BOB, "bob", None), 9, PHONE_ID),
            set_at(OwnSetting::Receipts { on: false }, 9, PHONE_ID),
        ];
        h.apply(&heard(from, all));
        h.apply(&asked(from));
    }
    assert_eq!(kept(bob(&h)), kept(bob(&mine())));
    assert!(h.own_settings.is_empty() && h.note_news().is_empty());
}

/// Set for somebody, or a group, that is not here yet: done when they are.
#[test]
fn what_comes_before_whom_it_is_about_waits_for_them() {
    let mut h = mine();
    let of_carol = OwnSetting::Nickname {
        of: "carol-key".into(),
        name: Some("Caro".into()),
    };
    let both = vec![set_at(of_carol, 9, PHONE_ID), set_at(muted(G), 9, PHONE_ID)];
    h.apply(&heard(PHONE, both));
    assert!(h.take_adopted().is_empty());
    let mut h = reopened(&h);
    h.set_request_prefs(false, false);
    h.apply(&InboundEvent::Message {
        sender_identity_key: "carol-key".into(),
        sender_username: "carol".into(),
        msg_id: "hello".into(),
        body: "hello".into(),
        sent_at: 1,
        reply: None,
        expire_secs: None,
        forwarded: false,
        sticker: None,
    });
    assert_eq!(h.contacts["carol"].nickname.as_deref(), Some("Caro"));
    h.groups.insert(G.into(), group("walks"));
    h.apply(&asked(PHONE));
    assert_eq!(h.groups[G].muted_until, Some(u64::MAX));
    assert_eq!(h.take_adopted().len(), 2);
}

/// A stranger who was turned down and blocked on one device is on the other: whether their
/// request came there or not.
#[test]
fn a_stranger_blocked_there_is_blocked_here() {
    let block = OwnSetting::Blocked {
        of: "eve-key".into(),
        on: true,
        name: None,
    };
    let told = heard(PHONE, vec![set_at(block, 9, PHONE_ID)]);
    for request_came in [true, false] {
        let mut h = mine();
        if request_came {
            h.screen_knock("eve-key", "eve", 5);
            assert_eq!(h.request_count(), 1);
        }
        h.apply(&told);
        assert_eq!(h.request_count(), 0);
        assert!(h.peer_blocked("eve-key"), "{request_came}");
        h.screen_knock("eve-key", "eve", 6);
        assert_eq!(h.request_count(), 0);
    }
}

/// A request answered on one device is answered on the other.
#[test]
fn a_request_answered_there_is_answered_here() {
    let mut h = mine();
    h.screen_knock("eve-key", "eve", 5);
    let mut declined = h.clone();
    let accept = contact(true, "eve-key", "eve", None);
    h.apply(&heard(PHONE, vec![set_at(accept.clone(), 9, PHONE_ID)]));
    assert_eq!(h.request_count(), 0);
    assert_eq!(h.pinned_contact_key("eve"), Some("eve-key"));

    let decline = contact(false, "eve-key", "eve", Some(Upto::default()));
    declined.apply(&heard(PHONE, vec![set_at(decline, 9, PHONE_ID)]));
    assert_eq!(declined.request_count(), 0);
    assert!(!declined.contacts.contains_key("eve"));

    // It may come before the request does.
    let mut h = mine();
    h.apply(&heard(PHONE, vec![set_at(accept, 9, PHONE_ID)]));
    h.screen_knock("eve-key", "eve", 5);
    assert_eq!(h.request_count(), 0);
    assert_eq!(h.pinned_contact_key("eve"), Some("eve-key"));
}

/// Eve asks, and the user finds her by name instead of answering: she is that contact, with what
/// was set for her, and there is no request any more. Somebody else who goes by her name still is
/// a stranger.
#[test]
fn a_request_of_who_is_a_contact_already_is_done() {
    let mut h = mine();
    h.screen_knock("eve-key", "eve", 5);
    h.screen_knock("other-key", "eve", 6);
    assert_eq!(h.request_count(), 2);
    h.pin_contact("eve", "eve-key", true);
    h.set_for_contact("eve", |c| c.nickname = Some("Evie".into()));
    h.contact_added_here("eve", "eve-key");
    assert!(!h.request_pending_for_key("eve-key"));
    let eve = &h.contacts["eve"];
    assert!(eve.verified && eve.nickname.as_deref() == Some("Evie"));
    assert_eq!(h.username_for_peer("eve-key").as_deref(), Some("eve"));
    assert!(!h.accept_request("other-key"), "the name is hers");
    assert!(h.request_pending_for_key("other-key"));
}

/// Requests looked at on one device are not new on the other, until something new comes.
#[test]
fn a_request_seen_there_is_not_new_here() {
    let (mut laptop, mut phone) = (mine(), phone());
    for h in [&mut laptop, &mut phone] {
        h.screen_knock("eve-key", "eve", 5);
    }
    laptop.requests_seen_here();
    assert_eq!(laptop.requests_unseen(), 0);
    phone.apply(&to_tell(&laptop, "my-laptop"));
    assert_eq!((phone.request_count(), phone.requests_unseen()), (1, 0));
    phone.screen_knock("eve-key", "eve", 6);
    phone.apply(&to_tell(&laptop, "my-laptop"));
    assert_eq!(phone.requests_unseen(), 1);
    // Answered, there is nothing left to say about it.
    laptop.contact_added_here("eve", "eve-key");
    assert_eq!(laptop.settings_to_tell(), ["contact eve-key"]);
}

/// Nobody takes the place of a contact by the name another device knows them under.
#[test]
fn a_contact_added_there_takes_nobodys_name_here() {
    let mut h = mine();
    let other = contact(true, "another-key", "bob", None);
    h.apply(&heard(PHONE, vec![set_at(other, 9, PHONE_ID)]));
    assert_eq!(h.pinned_contact_key("bob"), Some(BOB));
}

/// A chat deleted on one device goes on the other, as far as it went there: what was written
/// since stays. And with it goes what was set for it before.
#[test]
fn a_chat_deleted_there_is_deleted_here() {
    let mut h = mine();
    h.set_for_contact("bob", |c| c.nickname = Some("Bobby".into()));
    h.set_for_contact("bob", |c| c.pinned = true);
    h.apply(&text(BOB, "a", "a"));
    h.apply(&text(BOB, "b", "b"));
    let mut phone = h.clone();
    phone.set_self_device(PHONE_ID, false);
    let upto = phone.conversation_upto(BOB, 100);
    phone.delete_conversation(BOB);
    phone.remove_contact("bob");
    phone.contact_deleted_here("bob", BOB, upto);
    let mut more = h.clone();
    h.apply(&to_tell(&phone, PHONE));
    assert!(!h.contacts.contains_key("bob") && ids(&h, BOB).is_empty());

    more.apply(&text(BOB, "c", "c"));
    more.apply(&to_tell(&phone, PHONE));
    more.apply(&to_tell(&phone, PHONE));
    assert_eq!(ids(&more, BOB), ["c"]);
    assert_eq!(known_as(&more), None);
    assert!(!bob(&more).pinned);

    // An older word on what is deleted changes nothing any more.
    let old = set_at(nickname("Bobby"), 5, "0");
    more.apply(&heard(PHONE, vec![old]));
    assert_eq!(known_as(&more), None);
    // A new one does.
    more.set_for_contact("bob", |c| c.nickname = Some("Rob".into()));
    let mut phone = reopened(&phone);
    phone.apply(&text(BOB, "c", "c"));
    phone.apply(&to_tell(&more, "my-laptop"));
}

/// "Delete for both" says it in two ways, and either may come first. What was written in between, in
/// the same second even, stays: it is done once.
#[test]
fn a_chat_deleted_there_in_two_ways_is_deleted_once() {
    let mut h = mine();
    h.apply(&text(BOB, "a", "a"));
    let mut phone = h.clone();
    phone.set_self_device(PHONE_ID, false);
    let upto = phone.conversation_upto(BOB, 100);
    phone.contact_deleted_here("bob", BOB, upto.clone());
    phone.remove_contact("bob");
    let whole = told(PHONE, Change::delete_conversation(Some(upto)), false);
    let (one, other) = (to_tell(&phone, PHONE), whole);
    for (first, second) in [(&one, &other), (&other, &one)] {
        let mut h = h.clone();
        h.apply(first);
        assert!(ids(&h, BOB).is_empty());
        h.apply(&text(BOB, "c", "c"));
        h.apply(second);
        assert_eq!(ids(&h, BOB), ["c"]);
    }
}

/// A chat that is there again is not deleted on a device that asks later.
#[test]
fn a_deletion_of_what_is_back_is_not_told() {
    let mut h = mine();
    h.contact_deleted_here("bob", BOB, Upto::default());
    h.delete_group_here(G);
    h.remove_contact("bob");
    assert_eq!(h.settings_to_tell().len(), 2);
    h.pin_contact("bob", BOB, false);
    h.groups.insert(G.into(), group("walks"));
    assert!(h.settings_to_tell().is_empty());
}

#[test]
fn a_group_deleted_there_is_deleted_here() {
    let (mut laptop, mut phone) = (mine(), phone());
    for h in [&mut laptop, &mut phone] {
        h.groups.insert(G.into(), group("walks"));
        h.set_for_group(G, |g| g.pinned = true);
    }
    laptop.delete_group_here(G);
    phone.apply(&to_tell(&laptop, "my-laptop"));
    assert!(phone.groups.is_empty());
}

/// A message deleted only for ourselves: gone on the other device too, a contact's, one of ours
/// and a group's, whether it has come there or not; and it does not come back.
#[test]
fn a_message_deleted_for_me_there_is_deleted_here() {
    let mut h = mine();
    h.apply(&text(BOB, "a", "a"));
    h.apply(&told(PHONE, Change::delete("a"), true));
    h.apply(&told(PHONE, Change::delete("b"), true));
    h.apply(&text(BOB, "b", "b"));
    assert!(ids(&h, BOB).is_empty());

    h.set_request_prefs(false, false);
    let members = [("me", "me"), ("bob", BOB)].map(|(name, key)| GroupMember {
        username: name.into(),
        identity_key: key.into(),
    });
    let mut walks = group("walks");
    walks.members = members.into();
    h.groups.insert(G.into(), walks);
    let said = |id: &str| InboundEvent::GroupMessage {
        sender_identity_key: BOB.into(),
        group_id: G.into(),
        msg_id: id.into(),
        body: id.into(),
        sent_at: 100,
        expire_secs: None,
        reply: None,
        forwarded: false,
        sticker: None,
        after: None,
        epoch: None,
    };
    let gone = |from: &str, id: &str| InboundEvent::SelfChanged {
        sender_identity_key: from.into(),
        peer_key: G.into(),
        change: Change::delete(id),
        theirs: true,
    };
    let left = |h: &History| h.groups[G].messages.len();
    h.apply(&said("a"));
    assert_eq!(left(&h), 1);
    h.apply(&gone(BOB, "a")); // not one of ours to say so
    assert_eq!(left(&h), 1);
    h.apply(&gone(PHONE, "a"));
    h.apply(&gone(PHONE, "b"));
    h.apply(&said("a"));
    h.apply(&said("b"));
    assert_eq!(left(&h), 0);
    h.apply(&said("c"));
    assert_eq!(left(&h), 1);
}

/// The line a call leaves is on the other device too, once.
#[test]
fn a_call_that_ended_there_is_in_the_thread_here() {
    let call = |from: &str, of: &str, at: u64| {
        let line = CallLine {
            convo: of.into(),
            text: "📞 Call · 0:03".into(),
            at,
        };
        let calls = vec![line];
        news(
            from,
            OwnNews {
                calls,
                ..Default::default()
            },
        )
    };
    let mut h = mine();
    h.groups.insert(G.into(), group("walks"));
    for of in [BOB, G, "somebody else"] {
        h.apply(&call(PHONE, of, 70));
        h.apply(&call(PHONE, of, 70));
        h.apply(&call(PHONE, of, 80));
        h.apply(&call(BOB, of, 90));
    }
    let lines = |messages: &[StoredMessage]| {
        let lines = messages.iter().map(|m| (m.system, m.sent_at));
        lines.collect::<Vec<_>>()
    };
    assert_eq!(lines(h.messages(BOB)), [(true, 70), (true, 80)]);
    assert_eq!(lines(&h.groups[G].messages), [(true, 70), (true, 80)]);
    assert!(!h.conversations.contains_key("somebody else"));
}

/// Who receives a message tells the device that sent it: that one tells our others, once, and
/// they show it as arrived. Nobody else can say so.
#[test]
fn what_arrived_is_shown_on_both() {
    let receipt = |from: &str, ids: [&str; 2], seen: bool| InboundEvent::Receipt {
        sender_identity_key: from.into(),
        ids: ids.map(str::to_string).into(),
        seen,
    };
    let (mut laptop, mut phone) = (mine(), phone());
    for h in [&mut laptop, &mut phone] {
        for id in ["a", "b", "c"] {
            h.record(BOB, Direction::Outgoing, id, id, 1);
        }
        h.apply(&receipt(BOB, ["c", "?"], true));
    }
    let came = receipt(BOB, ["a", "c"], false);
    let first = laptop.first_heard_arrived(&came).unwrap();
    assert_eq!((&*first.convo, &*first.ids), (BOB, &["a".to_string()][..]));
    laptop.apply(&came);
    assert_eq!(laptop.first_heard_arrived(&came), None);
    let read = receipt(BOB, ["b", "c"], true);
    assert_eq!(laptop.first_heard_arrived(&read), None);

    let told = |from: &str| {
        let delivered = vec![first.clone()];
        news(
            from,
            OwnNews {
                delivered,
                ..Default::default()
            },
        )
    };
    let status = |h: &History, id: &str| h.message(BOB, id).unwrap().status;
    phone.apply(&told(BOB));
    assert_eq!(status(&phone, "a"), DeliveryStatus::Sent);
    phone.apply(&told("my-laptop"));
    assert_eq!(status(&phone, "a"), DeliveryStatus::Delivered);
    assert_eq!(status(&phone, "b"), DeliveryStatus::Sent);
    assert_eq!(status(&phone, "c"), DeliveryStatus::Seen);
}

/// What was read on one device is read on the other, in a group as well, also if it comes later.
#[test]
fn what_was_read_there_is_read_here() {
    let read = |of: &str, ids: [&str; 2]| InboundEvent::SelfReadSeen {
        sender_identity_key: PHONE.into(),
        peer_key: of.into(),
        ids: ids.map(str::to_string).into(),
    };
    let mut h = mine();
    h.apply(&text(BOB, "a", "a"));
    h.apply(&read(BOB, ["a", "b"]));
    let mut h = reopened(&h);
    h.apply(&text(BOB, "b", "b"));
    h.apply(&text(BOB, "c", "c"));
    assert_eq!(h.unseen_incoming_ids(BOB), ["c"]);

    let mut walks = group("walks");
    let of_bob = |id: &str| StoredMessage {
        msg_id: id.into(),
        direction: Direction::Incoming,
        sender: Some(BOB.into()),
        ..h.message(BOB, "c").unwrap().clone()
    };
    walks.messages = vec![of_bob("ga"), of_bob("gc")];
    let later = of_bob("gb");
    h.groups.insert(G.into(), walks);
    h.apply(&read(G, ["ga", "gb"]));
    assert_eq!(h.unseen_group_ids(G), ["gc"]);
    h.groups.get_mut(G).unwrap().messages.push(later);
    h.settle_settings();
    assert_eq!(h.unseen_group_ids(G), ["gc"]);
}

/// What we wrote in a group on one device is not new on the other; what a member wrote is.
#[test]
fn what_we_wrote_in_a_group_there_is_not_new_here() {
    let mut h = mine();
    h.groups.insert(G.into(), group("walks"));
    let said = |h: &mut History, sender: &str, id: &str| {
        let (sender, at) = (h.group_sender(G, sender), Arrival::sent_here(1));
        h.record_group_text(G, &sender, id, id, 1, None, None, at, None);
        let (sender, file) = (sender.as_str(), format!("{id}-file"));
        let it = r#"{"blob_id":"b","key":"","filename":"f","size":1,"content_hash":"","ts":1}"#;
        let it = serde_json::from_str(it).unwrap();
        h.record_group_attachment(G, sender, &file, it, 1, None);
        assert!(h.group_message(G, id).is_some() && h.group_message(G, &file).is_some());
    };
    said(&mut h, PHONE, "ours");
    assert_eq!(h.group_unread(G), 0);
    said(&mut h, BOB, "theirs");
    assert_eq!(h.unseen_group_ids(G), ["theirs", "theirs-file"]);
}

/// The first unlock with this: what is set from before is told once, others are asked, and what
/// they say was set since stands over it. What one device alone kept quiet is not told.
#[test]
fn a_device_that_begins_says_what_it_has_and_asks() {
    let mut h = mine();
    let from_before = |c: &mut ContactPin| {
        c.nickname = Some("from before".into());
        c.muted_until = Some(u64::MAX);
        c.archived = true;
    };
    assert!(h.with_contact_mut("bob", from_before));
    assert!(h.begin_settings(vec![OwnSetting::Receipts { on: false }]));
    assert!(!h.begin_settings(Vec::new()));
    let mut h = reopened(&h);
    assert!(!h.begin_settings(Vec::new()));
    let said: Vec<_> = h.note_news().iter().flat_map(|n| &n.set).collect();
    assert_eq!(said, [&nickname("").slot(), &"receipts ".to_string()]);
    assert!(h.note_news()[0].ask);
    assert_eq!(h.person_shows(), (Some(false), None));

    let mut phone = phone();
    phone.set_for_contact("bob", |c| c.nickname = Some("set since".into()));
    phone.apply(&to_tell(&h, "my-laptop"));
    assert_eq!(known_as(&phone), Some("set since"));
    assert_eq!(bob(&phone).muted_until, None);
    h.apply(&to_tell(&phone, PHONE));
    assert_eq!(known_as(&h), Some("set since"));

    // On its own there is nobody to ask.
    let mut alone = History::new();
    alone.pin_contact("bob", BOB, true);
    assert!(!alone.begin_settings(Vec::new()) && alone.note_news().is_empty());
}

/// Asked, a device says all that is set, to the one that asked.
#[test]
fn who_asks_is_told_everything() {
    let mut h = mine();
    h.set_for_contact("bob", |c| c.pinned = true);
    h.set_here(OwnSetting::Typing { on: false });
    h.forget_note_news();
    h.apply(&asked(PHONE));
    h.apply(&asked(PHONE));
    let news = h.note_news();
    assert_eq!(news.len(), 1);
    assert_eq!(news[0].only.as_deref(), Some(PHONE));
    assert_eq!(news[0].set.len(), 2);
}

/// The notes' timer set on both at once: each hears the other's, and both keep the later one.
#[test]
fn the_notes_timer_is_the_one_set_last() {
    let (mut here, mut there) = (mine(), phone());
    let mut told = Vec::new();
    for (h, secs) in [(&mut here, 60), (&mut there, 3600)] {
        h.set_timer(crate::NOTE_TO_SELF_PEER, Some(secs));
        h.tell_of_note_timer(Some(secs));
        let slot = OwnSetting::NotesTimer { secs: None }.slot();
        told.push((secs, h.setting(&slot).unwrap().clone()));
    }
    let last = told.iter().max_by_key(|(_, s)| (s.at, s.by.clone()));
    let last = last.unwrap().0;
    for (h, from, (secs, set)) in [
        (&mut here, PHONE, told[1].clone()),
        (&mut there, "my-laptop", told[0].clone()),
    ] {
        h.apply(&InboundEvent::SelfTimerUpdate {
            set: None,
            sender_identity_key: from.into(),
            peer_key: crate::NOTE_TO_SELF_PEER.into(),
            disappearing_secs: Some(secs),
        });
        h.apply(&heard(from, vec![set]));
        assert_eq!(h.timer(crate::NOTE_TO_SELF_PEER), Some(last));
    }
    // Changed since on a device that does not say when: that is what a third one is told.
    here.set_timer(crate::NOTE_TO_SELF_PEER, None);
    assert!(here.settings_to_tell().is_empty());
}

/// Our picture: the later one stays, and one from a version that does not say when is the latest.
#[test]
fn our_picture_is_the_one_set_last() {
    let picture = |n: u8| Some(format!("data:image/png;base64,AAA{n}"));
    let from_phone = |n: u8, set: Option<u64>| InboundEvent::SelfProfileUpdate {
        sender_identity_key: PHONE.into(),
        avatar: picture(n),
        set: set.map(|at| (at, PHONE_ID.to_string())),
    };
    let mut h = mine();
    h.set_my_avatar(picture(1));
    h.picture_set_here();
    assert!(h.note_news()[0].picture);
    h.apply(&from_phone(2, Some(5)));
    assert_eq!(h.my_avatar(), picture(1).as_deref());
    h.apply(&from_phone(3, Some(u64::MAX / 2)));
    assert_eq!(h.my_avatar(), picture(3).as_deref());
    h.apply(&from_phone(4, None));
    assert_eq!(h.my_avatar(), picture(4).as_deref());
}

/// The number that was compared is that of one key: it stays with it when the contact goes on
/// under another, and what else is set for them goes along.
#[test]
fn a_compared_number_is_that_of_one_key() {
    let mut h = mine();
    let verified = OwnSetting::Verified {
        of: "new-key".into(),
        on: true,
    };
    h.apply(&heard(PHONE, vec![set_at(verified, 9, PHONE_ID)]));
    assert!(!bob(&h).verified);
    h.settings_move(BOB, "new-key");
    assert!(!bob(&h).verified);
    h.pin_contact("bob", "new-key", false);
    h.settle_settings();
    assert!(bob(&h).verified);

    // Compared there for the key they had before, and handed on: a nickname is for the person, the
    // number is not one of the key they have now.
    let mut h = mine();
    h.pin_contact("bob", "new-key", false);
    h.handed_on.insert(BOB.into(), "new-key".into());
    let on = true;
    let before = OwnSetting::Verified { of: BOB.into(), on };
    let there = [before, nickname("Bobby")].map(|set| set_at(set, 9, PHONE_ID));
    h.apply(&heard(PHONE, there.into()));
    assert_eq!((bob(&h).verified, known_as(&h)), (false, Some("Bobby")));
}

/// One of a kind that a later version tells of is passed over, on the wire and in the history.
#[test]
fn a_setting_not_known_is_passed_over() {
    let known = serde_json::to_value(set_at(nickname("Bobby"), 9, PHONE_ID)).unwrap();
    let unknown = serde_json::json!({"what": "colour", "of": BOB, "is": 3, "at": 9, "by": "ee"});
    let json = serde_json::json!({"kept": [unknown, known], "begun": true});
    let mut h = mine();
    h.own_settings = serde_json::from_value(json).unwrap();
    assert_eq!(h.settings_to_tell(), [nickname("").slot()]);
}

/// A history from before opens, with nothing set, and one that says nothing of it is written as
/// it was.
#[test]
fn a_history_without_it_opens() {
    let h = mine();
    let json = serde_json::to_value(&h).unwrap();
    assert!(json.get("own_settings").is_none());
    let h: History = serde_json::from_value(json).unwrap();
    assert!(h.own_settings.is_empty());
}

/// What another device handed over is taken as it stands there: the later one of two.
#[test]
fn settings_come_with_the_history_of_another_device() {
    let (mut here, mut there) = (mine(), phone());
    there.set_for_contact("bob", |c| c.nickname = Some("there".into()));
    here.set_for_contact("bob", |c| c.pinned = true);
    there.begin_settings(Vec::new());
    let mut fresh = there.clone();
    fresh.drop_own_sending();
    assert!(fresh.begin_settings(Vec::new()), "it asks for itself");
    here.merge_from(&there);
    assert_eq!(known_as(&here), Some("there"));
    assert!(bob(&here).pinned);
}

/// As many as anybody sets are kept, and no more.
#[test]
fn there_is_an_end_to_what_is_kept() {
    let mut h = mine();
    let of = |n: usize| muted(&format!("{n}"));
    let many = (0..5_000).map(|n| set_at(of(n), 9, PHONE_ID)).collect();
    h.apply(&heard(PHONE, many));
    assert_eq!(h.settings_to_tell().len(), 4096);
    let long = "x".repeat(600);
    let too_long = vec![
        set_at(nickname(&long), 9, PHONE_ID),
        set_at(muted(&long), 9, PHONE_ID),
        set_at(nickname("ok"), 9, &long),
    ];
    let mut h = mine();
    h.apply(&heard(PHONE, too_long));
    assert!(h.own_settings.is_empty());
}

/// A device that was away for longer than the relay keeps things asks for what is set: that a
/// group was deleted months ago is still known.
#[test]
fn a_group_deleted_long_ago_is_deleted_on_a_device_that_was_away() {
    let (mut laptop, mut phone) = (mine(), phone());
    for h in [&mut laptop, &mut phone] {
        h.groups.insert(G.into(), group("walks"));
        h.groups.insert("other".into(), group("other"));
    }
    let gone = OwnSetting::GroupGone {
        of: G.into(),
        list: None,
        left: false,
    };
    let months_ago = (unix_now() - 60 * 24 * 3600) * 1000;
    laptop.apply(&heard(PHONE, vec![set_at(gone, months_ago, PHONE_ID)]));
    laptop.delete_group_here("other");
    phone.merge_from(&laptop);
    assert!(phone.groups.is_empty());
}

/// A contact's new key is accepted on the phone first, and something set for him under it there,
/// before or after something of the kind here: the later one stands once he goes on under that key
/// here, and only that one is kept.
#[test]
fn of_what_was_set_under_two_keys_the_later_stands() {
    for (there, stands) in [(-5, "here"), (5, "there")] {
        let mut h = mine();
        h.set_for_contact("bob", |p| p.nickname = Some("here".into()));
        let at = h.setting(&nickname("").slot()).unwrap().at;
        let set = OwnSetting::Nickname {
            of: "new-key".into(),
            name: Some("there".into()),
        };
        let at = at.saturating_add_signed(there);
        h.apply(&heard(PHONE, vec![set_at(set, at, PHONE_ID)]));
        h.contacts.get_mut("bob").unwrap().identity_key = "new-key".into();
        h.handed_on.insert(BOB.into(), "new-key".into());
        h.carry_conversation(BOB, "new-key");
        h.settle_settings();
        assert_eq!(known_as(&h), Some(stands));
        assert_eq!(kept(&h.own_settings)["kept"].as_array().unwrap().len(), 1);
    }
}
