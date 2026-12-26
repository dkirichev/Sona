//! Group events from a device nobody has placed yet (`held`). Bob's history: he reads a group
//! of carol, dave and max. A key `x` goes with the signing key `x/sig`.

use super::claims_tests::{bobs, group, learn, mispaired, own, roster};
use super::*;
use crate::multidevice::{ResolvedDevices, RosterUpdate};

pub(super) type Found = (ResolvedDevices, RosterUpdate);

const T: u64 = 100_000;
const MEMBERS: [(&str, &str); 4] = [
    ("bob", "bob"),
    ("carol", "carol"),
    ("dave", "dave"),
    ("max", "max"),
];

pub(super) fn bob_reads() -> History {
    let mut h = bobs();
    group(&mut h, "g", &MEMBERS);
    h
}

pub(super) fn said(device: &str, id: &str, sent_at: u64) -> InboundEvent {
    InboundEvent::GroupMessage {
        sender_identity_key: device.into(),
        group_id: "g".into(),
        msg_id: id.into(),
        body: id.into(),
        sent_at,
        expire_secs: None,
        reply: None,
        forwarded: false,
        after: None,
        epoch: None,
        sticker: None,
    }
}

fn deletes(device: &str, id: &str) -> InboundEvent {
    InboundEvent::GroupMessageDeleted {
        sender_identity_key: device.into(),
        group_id: "g".into(),
        msg_id: id.into(),
    }
}

/// `name`'s account: its key is the name, its laptop `<name>-laptop`.
pub(super) fn with_laptop(name: &str) -> Found {
    let laptop = own("l1", &format!("{name}-laptop"));
    roster(0, 0, &[own("0", name), laptop])
}

fn alone(name: &str) -> Found {
    roster(0, 0, &[own("0", name)])
}

/// Every member with one device, but for those in `some`.
pub(super) fn answers(some: &[(&str, Found)]) -> Vec<(String, Found)> {
    MEMBERS
        .iter()
        .map(|(name, _)| {
            let found = some.iter().find(|(n, _)| n == name);
            let found = found.map_or_else(|| alone(name), |(_, found)| found.clone());
            (name.to_string(), found)
        })
        .collect()
}

pub(super) fn look(h: &mut History, found: &[(String, Found)], now: u64) -> Vec<InboundEvent> {
    let look = h.next_look().expect("something waits for it");
    h.conclude_look(&look, Some(found), now)
}

/// Who said what in the group, system lines as they are.
pub(super) fn shown(h: &History) -> Vec<(String, String)> {
    let messages = &h.group("g").unwrap().messages;
    messages
        .iter()
        .map(|m| (m.sender.clone().unwrap_or_default(), m.body.clone()))
        .collect()
}

fn pairs(of: &[(&str, &str)]) -> Vec<(String, String)> {
    of.iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

#[test]
fn a_members_new_device_is_shown_once_every_member_was_looked_at() {
    let mut h = bob_reads();
    h.apply_at(&said("carol-laptop", "one", T), T);
    h.apply_at(&said("carol-laptop", "two", T + 1), T + 1);
    assert_eq!(shown(&h), []);
    let wanted = h.next_look().unwrap();
    assert_eq!(wanted.names, ["bob", "carol", "dave", "max"]);
    assert_eq!(wanted.group_id, "g");
    assert!(wanted.wait.is_zero());

    let found = answers(&[("carol", with_laptop("carol"))]);
    let released = look(&mut h, &found, T + 5);
    assert_eq!(released.len(), 2);
    assert_eq!(released[0].sender_identity_key(), "carol-laptop");
    let both = pairs(&[("carol", "one"), ("carol", "two")]);
    assert_eq!(shown(&h), both);
    assert!(h.next_look().is_none());
    assert_eq!(h.held_group_events("g"), 0);
    // From then on at once.
    h.apply_at(&said("carol-laptop", "three", T + 9), T + 9);
    assert_eq!(shown(&h).len(), 3);
}

/// Pinning one member's roster is not a look at them all: it shows nothing that waits.
#[test]
fn one_members_roster_shows_nothing_that_waits() {
    let mut h = bob_reads();
    h.apply_at(&said("carol-laptop", "one", T), T);
    learn(&mut h, "carol", &with_laptop("carol"));
    assert_eq!(shown(&h), []);
    // What follows goes below it, however long the look takes.
    h.apply_at(&said("carol-laptop", "two", T + 90), T + 90);
    h.apply_at(&said("dave", "dave's", T + 95), T + 95);
    let found = answers(&[("carol", with_laptop("carol"))]);
    assert_eq!(look(&mut h, &found, T + 200).len(), 1);
    let order = pairs(&[("carol", "one"), ("carol", "two"), ("dave", "dave's")]);
    assert_eq!(shown(&h), order);
}

#[test]
fn a_strangers_device_is_nobodys_and_its_words_are_dropped() {
    let mut h = bob_reads();
    h.apply_at(&said("stranger", "x", T), T);
    // Until somebody could be asked, it waits.
    let wanted = h.next_look().unwrap();
    assert!(h.conclude_look(&wanted, None, T + 60).is_empty());
    h.reap(T + 3 * 24 * 3600);
    assert_eq!(h.held_group_events("g"), 1);

    assert!(look(&mut h, &answers(&[]), T + 60).is_empty());
    assert_eq!(shown(&h), []);
    assert!(h.next_look().is_none(), "nothing new to ask");
    h.reap(T + HELD_GROUP_CONTENT_TTL_SECS + 1);
    assert_eq!(h.held_group_events("g"), 0);
}

/// The relay could not answer for one member: nothing is concluded, however long it takes, and
/// the next look starts later each time. A look that shows something starts afresh.
#[test]
fn a_look_without_every_answer_is_made_again() {
    let mut h = bob_reads();
    h.apply_at(&said("carol-laptop", "one", T), T);
    let mut waits = Vec::new();
    for n in 1..9 {
        let wanted = h.next_look().unwrap();
        waits.push(wanted.wait);
        assert!(h.conclude_look(&wanted, None, T + n * 3600).is_empty());
    }
    assert!(waits.windows(2).all(|w| w[0] <= w[1]), "{waits:?}");
    let longest = h.next_look().unwrap().wait;
    assert!(longest > std::time::Duration::from_secs(240), "{longest:?}");
    let found = answers(&[("carol", with_laptop("carol"))]);
    assert_eq!(look(&mut h, &found, T + 12 * 3600).len(), 1);
    assert_eq!(shown(&h), pairs(&[("carol", "one")]));
    h.apply_at(&said("dave-laptop", "two", T), T + 12 * 3600);
    assert!(h.next_look().unwrap().wait.is_zero());
}

/// A device linked while the relay was being asked about another one: the answers may be from
/// before it was, so they say nothing about it.
#[test]
fn a_device_that_writes_during_a_look_takes_another_one() {
    let mut h = bob_reads();
    h.apply_at(&said("stranger", "x", T), T);
    let wanted = h.next_look().unwrap();
    h.apply_at(&said("carol-laptop", "one", T + 1), T + 1);
    let before = answers(&[]);
    assert!(h.conclude_look(&wanted, Some(&before), T + 2).is_empty());
    h.reap(T + HELD_GROUP_CONTENT_TTL_SECS + 60);
    assert_eq!(
        h.held_group_events("g"),
        1,
        "the stranger's is gone, hers is not"
    );
    let found = answers(&[("carol", with_laptop("carol"))]);
    assert_eq!(
        look(&mut h, &found, T + HELD_GROUP_CONTENT_TTL_SECS + 61).len(),
        1
    );
    assert_eq!(shown(&h), pairs(&[("carol", "one")]));
}

/// The list changed while the relay was asked: not everybody on it was looked at.
#[test]
fn a_look_at_an_older_list_concludes_nothing() {
    let mut h = bob_reads();
    h.apply_at(&said("erin-laptop", "one", T), T);
    let wanted = h.next_look().unwrap();
    let mut members = MEMBERS.to_vec();
    members.push(("erin", "erin"));
    group(&mut h, "g", &members);
    assert!(h
        .conclude_look(&wanted, Some(&answers(&[])), T + 2)
        .is_empty());
    assert!(h.next_look().unwrap().names.contains(&"erin".to_string()));
}

/// Two members publish the same device: whose words these are, nobody can say — unless the
/// key's holder does.
#[test]
fn a_device_two_members_publish_is_shown_as_neithers_unless_it_is_proven() {
    let maxs = roster(0, 0, &[own("0", "max"), mispaired("m1", "carol-laptop")]);
    let found = answers(&[("carol", with_laptop("carol")), ("max", maxs)]);
    let mut other_way: Vec<_> = found.clone();
    other_way.reverse();
    for found in [found, other_way] {
        for proven in [false, true] {
            let mut h = bob_reads();
            if proven {
                let vouched = ("carol-laptop".to_string(), "carol-laptop/sig".to_string());
                h.note_proven(&[vouched]);
            }
            h.apply_at(&said("carol-laptop", "one", T), T);
            look(&mut h, &found, T + 5);
            let expected: &[_] = if proven { &[("carol", "one")] } else { &[] };
            assert_eq!(shown(&h), pairs(expected), "proven: {proven}");
        }
    }
}

/// A device of our own, linked since: its message is ours, and its reaction too.
#[test]
fn a_device_of_our_own_is_ours() {
    let mut h = bob_reads();
    h.apply_at(&said("dave", "dave's", T), T);
    h.apply_at(&said("bob-laptop", "mine", T + 1), T + 1);
    h.apply_at(
        &InboundEvent::GroupReaction {
            sender_identity_key: "bob-laptop".into(),
            group_id: "g".into(),
            target_msg_id: "dave's".into(),
            emoji: "👍".into(),
            add: true,
        },
        T + 2,
    );
    let ours = with_laptop("bob");
    learn(&mut h, "bob", &ours);
    h.adopt_self(&ours.0);
    assert_eq!(look(&mut h, &answers(&[("bob", ours)]), T + 5).len(), 2);
    assert_eq!(shown(&h), pairs(&[("dave", "dave's"), ("bob", "mine")]));
    let reactions = &h.group_message("g", "dave's").unwrap().reactions;
    assert_eq!(reactions[0].reactor, "", "stored as ours");
}

/// A member who goes by another name now, as they told us: that name is asked for too, and its
/// roster is the one that has their new device.
#[test]
fn a_renamed_members_new_name_is_looked_at_as_well() {
    let mut h = bob_reads();
    h.apply(&InboundEvent::Renamed {
        sender_identity_key: "carol".into(),
        new_username: "caz".into(),
    });
    h.apply_at(&said("carol-laptop", "one", T), T);
    let wanted = h.next_look().unwrap();
    assert_eq!(wanted.names, ["bob", "carol", "caz", "dave", "max"]);
    let mut found = answers(&[]);
    found.push(("caz".into(), with_laptop("carol")));
    assert_eq!(h.conclude_look(&wanted, Some(&found), T + 5).len(), 1);
    assert_eq!(shown(&h), pairs(&[("carol", "one")]));
}

#[test]
fn a_blocked_members_new_device_says_nothing() {
    let mut h = bob_reads();
    h.with_contact_mut("carol", |pin| pin.blocked = true);
    h.apply_at(&said("carol-laptop", "one", T), T);
    let found = answers(&[("carol", with_laptop("carol"))]);
    assert!(look(&mut h, &found, T + 5).is_empty());
    assert_eq!((shown(&h), h.held_group_events("g")), (vec![], 0));
}

#[test]
fn a_group_we_left_shows_nothing_more() {
    let mut h = bob_reads();
    h.apply_at(&said("carol-laptop", "one", T), T);
    let wanted = h.next_look().unwrap();
    h.set_group_left("g", true);
    assert!(h.next_look().is_none());
    let found = answers(&[("carol", with_laptop("carol"))]);
    assert!(h.conclude_look(&wanted, Some(&found), T + 5).is_empty());
    assert_eq!(shown(&h), []);
}

/// What is done to a waiting message waits behind it, whichever device does it; a message that
/// is in the thread already is changed at once.
#[test]
fn what_is_done_to_a_waiting_message_waits_behind_it() {
    let mut h = bob_reads();
    h.apply_at(&said("carol", "there", T), T);
    for id in ["gone", "edited", "liked"] {
        h.apply_at(&said("carol-laptop", id, T + 1), T + 1);
    }
    // From carol's phone and dave's, both known.
    h.apply_at(&deletes("carol", "gone"), T + 2);
    h.apply_at(
        &InboundEvent::GroupMessageEdited {
            sender_identity_key: "carol".into(),
            group_id: "g".into(),
            msg_id: "edited".into(),
            body: "better".into(),
            at: None,
        },
        T + 2,
    );
    h.apply_at(
        &InboundEvent::GroupReaction {
            sender_identity_key: "dave".into(),
            group_id: "g".into(),
            target_msg_id: "liked".into(),
            emoji: "👍".into(),
            add: true,
        },
        T + 2,
    );
    h.apply_at(&deletes("carol", "there"), T + 3);
    assert_eq!(shown(&h), []);
    let found = answers(&[("carol", with_laptop("carol"))]);
    look(&mut h, &found, T + 5);
    assert_eq!(shown(&h), pairs(&[("carol", "better"), ("carol", "liked")]));
    let liked = h.group_message("g", "liked").unwrap();
    assert_eq!(liked.reactions[0].reactor, "dave");
}

/// A change to the group is kept like content is, and applied when its device turns out to be
/// a member's; one that was made after it stands.
#[test]
fn a_rename_a_timer_and_a_departure_are_applied_once_their_device_is_known() {
    let renamed = |device: &str, name: &str| InboundEvent::GroupRenamed {
        sender_identity_key: device.into(),
        group_id: "g".into(),
        name: name.into(),
        at: None,
    };
    let timer = |device: &str, secs| InboundEvent::GroupTimerUpdate {
        sender_identity_key: device.into(),
        group_id: "g".into(),
        disappearing_secs: secs,
        at: None,
    };
    let found = answers(&[
        ("carol", with_laptop("carol")),
        ("dave", with_laptop("dave")),
    ]);
    let mut h = bob_reads();
    h.apply_at(&renamed("carol-laptop", "Walks"), T);
    h.apply_at(&timer("carol-laptop", Some(3600)), T + 1);
    h.apply_at(
        &InboundEvent::GroupMemberLeft {
            sender_identity_key: "dave-laptop".into(),
            group_id: "g".into(),
            epoch: None,
        },
        T + 2,
    );
    let g = h.group("g").unwrap();
    assert_eq!((g.name.as_str(), g.disappearing_secs), ("", None));
    assert_eq!(g.members.len(), 4);
    // Also after a restart.
    let mut h: History = serde_json::from_value(serde_json::to_value(&h).unwrap()).unwrap();
    assert_eq!(look(&mut h, &found, T + 5).len(), 3);
    let g = h.group("g").unwrap();
    assert_eq!(
        (g.name.as_str(), g.disappearing_secs),
        ("Walks", Some(3600))
    );
    assert!(g.members.iter().all(|m| m.username != "dave"));
    let lines = pairs(&[
        ("", "carol renamed the group to \"Walks\""),
        ("", "dave left the group"),
    ]);
    assert_eq!(shown(&h), lines);

    // The phone renamed it meanwhile.
    let mut h = bob_reads();
    h.apply_at(&renamed("carol-laptop", "Walks"), unix_now());
    h.apply_at(&renamed("carol", "Hikes"), unix_now());
    h.apply_at(&said("carol-laptop", "one", unix_now()), unix_now());
    // (Also if the app was started again since.)
    let mut h: History = serde_json::from_value(serde_json::to_value(&h).unwrap()).unwrap();
    look(&mut h, &found, unix_now());
    assert_eq!(h.group("g").unwrap().name, "Hikes");
    // …or by dave's laptop, which is known first: carol's, still nobody's, was before that.
    let mut h = bob_reads();
    h.apply_at(&renamed("carol-laptop", "Walks"), unix_now());
    h.apply_at(&renamed("dave-laptop", "Hikes"), unix_now());
    let daves = answers(&[("carol", alone("carol")), ("dave", with_laptop("dave"))]);
    look(&mut h, &daves, unix_now());
    assert_eq!(h.group("g").unwrap().name, "Hikes");
    assert_eq!(h.held_group_events("g"), 0);
    // One made after that counts, however soon.
    let mut h = bob_reads();
    h.apply_at(&renamed("carol", "Hikes"), unix_now());
    h.apply_at(&renamed("carol-laptop", "Walks"), unix_now());
    look(&mut h, &found, unix_now());
    assert_eq!(h.group("g").unwrap().name, "Walks");
}

/// A version that does not know a change of the group's reads a deletion of no message.
#[test]
fn an_older_version_opens_what_is_kept_here() {
    let mut h = bob_reads();
    let rename = InboundEvent::GroupRenamed {
        sender_identity_key: "carol-laptop".into(),
        group_id: "g".into(),
        name: "Walks".into(),
        at: None,
    };
    h.apply_at(&rename, T);
    h.apply_at(&said("carol-laptop", "one", T), T);
    let kept = serde_json::to_value(&h).unwrap()["held_group_content"]["g"].clone();
    assert_eq!(kept[0]["content"]["Delete"]["msg_id"], "");
    // Content is written as it always was.
    assert!(kept[1].get("change").is_none(), "{}", kept[1]);
    assert_eq!(kept[1]["content"]["Message"]["msg_id"], "one");

    // A kind that only a later version knows is nothing here, and costs nothing else.
    let mut v = serde_json::to_value(&h).unwrap();
    v["held_group_content"]["g"][0]["change"] = serde_json::json!({ "Painted": { "red": 1 } });
    v["groups"]["g"]["left_out"] = serde_json::json!([
        { "username": "carol", "identity_key": "carol", "why": "Asleep" },
        { "username": "dave", "identity_key": "dave", "why": "Refused" },
    ]);
    let later: History = serde_json::from_value(v.clone()).unwrap();
    assert_eq!(later.held_group_content["g"][0].change, None);
    assert_eq!(later.group("g").unwrap().left_out.len(), 1);

    // And what an older one wrote, with or without the device, opens here.
    let older = v["held_group_content"]["g"].as_array_mut().unwrap();
    older.remove(0);
    let mut nameless = older[0].clone();
    nameless["device"] = serde_json::Value::Null;
    nameless["sender"] = "carol".into();
    nameless["content"]["Message"]["msg_id"] = "two".into();
    older.push(nameless);
    let mut h: History = serde_json::from_value(v).unwrap();
    let found = answers(&[("carol", with_laptop("carol"))]);
    assert_eq!(look(&mut h, &found, T + 5).len(), 2);
    assert!(h.group_message("g", "one").is_some() && h.group_message("g", "two").is_some());
}

/// Somebody let into the group brings along the last minutes only; somebody who was in it all
/// the time, everything.
#[test]
fn who_is_let_in_does_not_bring_along_what_they_wrote_outside() {
    let late = HELD_GROUP_CONTENT_TTL_SECS + 60;
    let without_dave: Vec<_> = MEMBERS.into_iter().filter(|m| m.0 != "dave").collect();
    let mut h = bobs();
    group(&mut h, "g", &without_dave);
    h.apply_at(&said("dave", "outside", T), T);
    h.apply_at(&said("dave", "just now", T + late), T + late);
    let before = h.group("g").unwrap().members.clone();
    group(&mut h, "g", &MEMBERS);
    h.release_after_epoch("g", Some(&before), T + late + 5);
    assert_eq!(shown(&h), pairs(&[("dave", "just now")]));
    assert_eq!(h.held_group_events("g"), 0);

    // Carol's laptop became known by the way, and an epoch about somebody else comes before
    // the look.
    let mut h = bobs();
    group(&mut h, "g", &without_dave);
    h.apply_at(&said("carol-laptop", "hers", T), T);
    learn(&mut h, "carol", &with_laptop("carol"));
    group(&mut h, "g", &MEMBERS);
    h.release_after_epoch("g", Some(&before), T + late);
    assert_eq!(shown(&h), pairs(&[("carol", "hers")]));
}

/// The first messages of a group whose invite waited for days are shown when it is accepted.
#[test]
fn what_waited_for_an_invite_is_shown_with_it() {
    let mut h = bobs();
    h.apply_at(&said("dave", "days ago", T), T);
    let days = T + 3 * 24 * 3600;
    h.reap(days);
    group(&mut h, "g", &MEMBERS);
    h.release_after_epoch("g", None, days);
    assert_eq!(shown(&h), pairs(&[("dave", "days ago")]));
}

/// Somebody floods the group from ever new devices: what a look placed with nobody makes room
/// first, so what no look has seen yet is still there.
#[test]
fn a_flood_does_not_push_out_what_was_not_looked_at() {
    let mut h = bob_reads();
    for n in 0..MAX_HELD_GROUP_EVENTS {
        h.apply_at(&said(&format!("stranger-{n}"), &format!("x{n}"), T), T);
    }
    look(&mut h, &answers(&[]), T + 1);
    h.apply_at(&said("carol-laptop", "one", T + 2), T + 2);
    for n in 0..MAX_HELD_GROUP_EVENTS / 2 {
        let device = format!("another-{n}");
        h.apply_at(&said(&device, &format!("y{n}"), T + 3), T + 3);
    }
    assert_eq!(h.held_group_events("g"), MAX_HELD_GROUP_EVENTS);
    let found = answers(&[("carol", with_laptop("carol"))]);
    assert_eq!(look(&mut h, &found, T + 5).len(), 1);
    assert_eq!(shown(&h), pairs(&[("carol", "one")]));
}

/// One group whose members cannot all be asked for does not keep the others from being looked at.
#[test]
fn a_group_without_answers_does_not_hold_up_another() {
    let mut h = bob_reads();
    group(&mut h, "h", &MEMBERS[..2]);
    let to = |group: &str| match said("carol-laptop", "one", T) {
        InboundEvent::GroupMessage {
            sender_identity_key,
            msg_id,
            body,
            sent_at,
            ..
        } => InboundEvent::GroupMessage {
            sender_identity_key,
            group_id: group.into(),
            msg_id,
            body,
            sent_at,
            expire_secs: None,
            reply: None,
            forwarded: false,
            after: None,
            epoch: None,
            sticker: None,
        },
        other => other,
    };
    h.apply_at(&to("g"), T);
    h.apply_at(&to("h"), T + 1);
    let first = h.next_look().unwrap();
    assert_eq!(first.group_id, "g");
    h.conclude_look(&first, None, T + 2);
    assert_eq!(h.next_look().unwrap().group_id, "h");
}

/// A contact's name as they are filed here is looked at too: the group may list an older one.
#[test]
fn a_member_who_is_a_contact_under_another_name_is_looked_at_under_it() {
    let mut h = bobs();
    group(&mut h, "g", &[("bob", "bob"), ("caro", "carol")]);
    h.apply_at(&said("carol-laptop", "one", T), T);
    let wanted = h.next_look().unwrap();
    assert_eq!(wanted.names, ["bob", "caro", "carol"]);
    // Her old name is somebody else's by now.
    let found = [
        ("caro".to_string(), alone("zoe")),
        ("carol".to_string(), with_laptop("carol")),
    ];
    assert_eq!(h.conclude_look(&wanted, Some(&found), T + 5).len(), 1);
    assert_eq!(shown(&h), pairs(&[("carol", "one")]));
}

/// A member's new device wrote for days while this one was offline.
#[test]
fn a_long_backlog_of_a_new_device_is_kept() {
    let mut h = bob_reads();
    for n in 0..200 {
        h.apply_at(&said("carol-laptop", &format!("m{n:03}"), T + n), T + 1_000);
    }
    // There is a bound, and whoever takes the most room comes up against it.
    let long = "x".repeat(MAX_HELD_GROUP_BYTES / 4);
    let found = answers(&[("carol", with_laptop("carol"))]);
    for n in 0..8 {
        let mut event = said("stranger", &format!("x{n}"), T);
        if let InboundEvent::GroupMessage { body, .. } = &mut event {
            *body = long.clone();
        }
        h.apply_at(&event, T + 1_001);
    }
    assert!(h.held_group_events("g") < 208);
    assert_eq!(look(&mut h, &found, T + 1_002).len(), 200);
    assert_eq!(shown(&h)[0].1, "m000");
}

/// What strangers send to groups nobody has heard of is bounded as a whole, whatever it is made
/// of, and what came last stays.
#[test]
fn what_waits_is_bounded_over_all_groups() {
    let mut h = bob_reads();
    let quote = "q".repeat(20_000);
    for n in 0..MAX_HELD_GROUP_CONTENT_GROUPS as u64 * 60 {
        let mut event = said("stranger", &format!("x{n}"), T);
        if let InboundEvent::GroupMessage {
            group_id, reply, ..
        } = &mut event
        {
            *group_id = format!("made-up-{}", n / 60);
            *reply = Some(crate::ReplyRef {
                msg_id: "quoted".into(),
                preview: quote.clone(),
            });
        }
        h.apply_at(&event, T + n);
    }
    let held: usize = h.held_group_content.values().flatten().count();
    assert!(held * quote.len() <= MAX_HELD_BYTES, "{held}");
    let last = format!("made-up-{}", MAX_HELD_GROUP_CONTENT_GROUPS - 1);
    assert!(h.held_group_events(&last) > 40);
}
