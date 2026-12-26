//! Whom an edit, a deletion and a waiting message of ours go to when the list of members changes
//! around them. Ann's history; the group is hers, but nothing here depends on that.

use super::super::claims_tests::{learn, own, roster};
use super::super::group_changes::GroupNews;
use super::super::known_names_tests::list;
use super::super::unsent::Unsent;
use super::*;

const G: &str = "g";
const TWO: &[(&str, &str)] = &[("ann", "ann"), ("bob", "bob")];
const THREE: &[(&str, &str)] = &[("ann", "ann"), ("bob", "bob"), ("dana", "dana")];

fn anns() -> History {
    let mut h = History::new();
    h.set_self_primary_key("ann");
    let ours = [own("0", "ann"), own("t", "tablet")];
    learn(&mut h, "ann", &roster(0, 0, &ours));
    assert!(matches!(
        h.adopt_group_epoch(&list(0, TWO)),
        GroupEpochOutcome::Created
    ));
    h
}

fn typed(id: &str) -> Unsent {
    serde_json::from_value(serde_json::json!({
        "msg_id": id, "convo": G, "username": "", "group": true, "body": id, "typed_at": 1,
    }))
    .unwrap()
}

/// Written, and out at once.
fn says(h: &mut History, id: &str) {
    h.record_group_message(G, "ann", id, id, 1, None, None);
    h.written_under(G, id, None);
}

fn takes(h: &mut History, seq: u64, members: &[(&str, &str)]) {
    assert!(matches!(
        h.adopt_group_epoch(&list(seq, members)),
        GroupEpochOutcome::Advanced
    ));
}

fn left(h: &mut History, who: &str, with: Option<u64>) {
    h.apply(&InboundEvent::GroupMemberLeft {
        sender_identity_key: who.into(),
        group_id: G.into(),
        epoch: with,
    });
}

/// Whom an edit of `id` is for, and whom its deletion.
fn whom(h: &History, id: &str) -> [Vec<String>; 2] {
    let mut h = h.clone();
    let edit = Change::edit(id, "other words");
    let news = [GroupNews::Edited(&edit), GroupNews::Deleted { msg_id: id }];
    news.map(|news| {
        assert!(h.tell_group(G, news, 1));
        let to = h.group_changes_in(G).pop().unwrap().to;
        let to = to.into_iter().map(|m| m.identity_key);
        to.filter(|key| key != "ann").collect()
    })
}

fn both(to: &[&str]) -> [Vec<String>; 2] {
    let to: Vec<String> = to.iter().map(|k| k.to_string()).collect();
    [to.clone(), to]
}

#[test]
fn a_change_of_a_message_goes_to_who_was_there_when_it_was_written() {
    let mut h = anns();
    says(&mut h, "before");
    takes(&mut h, 1, THREE);
    says(&mut h, "with dana");
    assert_eq!(whom(&h, "before"), both(&["bob"]));
    assert_eq!(whom(&h, "with dana"), both(&["bob", "dana"]));
    // Off the list, and on it again: what was said meanwhile is not hers, what was before is.
    takes(&mut h, 2, TWO);
    says(&mut h, "without dana");
    assert_eq!(
        whom(&h, "with dana"),
        both(&["bob"]),
        "she is not there now"
    );
    takes(&mut h, 3, THREE);
    says(&mut h, "again");
    for (id, to) in [
        ("before", &["bob"][..]),
        ("with dana", &["bob", "dana"]),
        ("without dana", &["bob"]),
        ("again", &["bob", "dana"]),
    ] {
        assert_eq!(whom(&h, id), both(to), "{id}");
    }
    // Kept with the group.
    let h: History = serde_json::from_value(serde_json::to_value(&h).unwrap()).unwrap();
    assert_eq!(whom(&h, "without dana"), both(&["bob"]));
}

/// Somebody who leaves without a number for when. What was written around then is deleted there too,
/// but of an edit they are told nothing: they may never have had it.
#[test]
fn who_left_and_came_back_is_told_no_words_of_what_they_may_not_have() {
    let mut h = anns();
    takes(&mut h, 1, THREE);
    takes(&mut h, 2, THREE);
    says(&mut h, "around then");
    left(&mut h, "dana", None);
    takes(&mut h, 3, TWO);
    says(&mut h, "after");
    takes(&mut h, 4, THREE);
    let [edit, deletion] = whom(&h, "around then");
    assert_eq!(
        (edit, deletion),
        (vec!["bob".into()], vec!["bob".into(), "dana".into()])
    );
    assert_eq!(whom(&h, "after"), both(&["bob"]));
}

/// Whoever says which list they left with has nothing of what was written under a later one, though
/// their leave is read only after that.
#[test]
fn what_was_written_under_a_list_after_the_one_they_left_with_is_not_theirs() {
    let mut h = anns();
    takes(&mut h, 1, THREE);
    says(&mut h, "around then");
    takes(&mut h, 2, THREE);
    says(&mut h, "later");
    left(&mut h, "dana", Some(1));
    takes(&mut h, 3, TWO);
    takes(&mut h, 4, THREE);
    let [edit, deletion] = whom(&h, "around then");
    assert_eq!(
        (edit, deletion),
        (vec!["bob".into()], vec!["bob".into(), "dana".into()])
    );
    assert_eq!(whom(&h, "later"), both(&["bob"]));
}

/// What waits here is for those its author saw, whoever signed the new list, and sealed or not.
#[test]
fn what_waits_is_not_for_somebody_who_is_let_in_meanwhile() {
    let mut h = anns();
    h.queue_unsent(typed("m"));
    takes(&mut h, 1, THREE);
    assert_eq!(h.unsent_by_id("m").unwrap().not_for, ["dana"]);
    h.queue_unsent(typed("n"));
    assert!(h.unsent_by_id("n").unwrap().not_for.is_empty());
    // It goes out only now, and is as old as it is.
    for id in ["m", "n"] {
        h.record_group_message(G, "ann", id, id, 1, None, None);
        let epoch = h.unsent_by_id(id).unwrap().epoch;
        h.written_under(G, id, epoch);
    }
    assert_eq!(whom(&h, "m"), both(&["bob"]));
    assert_eq!(whom(&h, "n"), both(&["bob", "dana"]));
}

/// Bob's key is another one in the next list (a new phone), and Dana's name: nobody new.
#[test]
fn another_key_or_name_is_nobody_new() {
    let mut h = anns();
    takes(&mut h, 1, THREE);
    says(&mut h, "m");
    h.queue_unsent(typed("w"));
    let now = &[
        ("ann", "ann"),
        ("bob", "bob's new phone"),
        ("diana", "dana"),
    ];
    takes(&mut h, 2, now);
    assert_eq!(whom(&h, "m"), both(&["bob's new phone", "dana"]));
    assert!(h.unsent_by_id("w").unwrap().not_for.is_empty());
    // And who was not there stays that under another key.
    let mut h = anns();
    says(&mut h, "before");
    takes(&mut h, 1, THREE);
    takes(
        &mut h,
        2,
        &[("ann", "ann"), ("bob", "bob"), ("dana", "her new phone")],
    );
    assert_eq!(whom(&h, "before"), both(&["bob"]));
}

/// A copy of what our other device wrote says under which list. One of an older version does not:
/// then it is the list there is here as it comes.
#[test]
fn a_copy_of_ours_says_when_it_was_written() {
    let copy = |id: &str, epoch| InboundEvent::GroupMessage {
        sender_identity_key: "tablet".into(),
        group_id: G.into(),
        msg_id: id.into(),
        body: id.into(),
        sent_at: 1,
        expire_secs: None,
        reply: None,
        forwarded: false,
        sticker: None,
        after: None,
        epoch,
    };
    let mut h = anns();
    takes(&mut h, 1, THREE);
    h.apply(&copy("late", Some(0)));
    h.apply(&copy("older version", None));
    assert_eq!(whom(&h, "late"), both(&["bob"]));
    assert_eq!(whom(&h, "older version"), both(&["bob", "dana"]));
    // What others write is theirs to change: nothing is noted of it.
    h.apply(&match copy("bob's", None) {
        InboundEvent::GroupMessage {
            group_id,
            msg_id,
            body,
            sent_at,
            ..
        } => InboundEvent::GroupMessage {
            sender_identity_key: "bob".into(),
            group_id,
            msg_id,
            body,
            sent_at,
            expire_secs: None,
            reply: None,
            forwarded: false,
            sticker: None,
            after: None,
            epoch: Some(7),
        },
        _ => unreachable!(),
    });
    assert_eq!(h.group_message(G, "bob's").unwrap().epoch, None);
}

/// A history from before any of this was noted: everybody who is in the group by then counts as
/// having been there, and whoever comes in after that does not get the old words.
#[test]
fn an_older_history_opens_and_knows_who_is_new_from_then_on() {
    let mut h = anns();
    takes(&mut h, 1, THREE);
    says(&mut h, "old");
    let mut all = serde_json::to_value(&h).unwrap();
    let group = &mut all["groups"][G];
    assert!(group.as_object_mut().unwrap().remove("absent").is_some());
    let message = &mut group["messages"][0];
    assert!(message.as_object_mut().unwrap().remove("epoch").is_some());
    let mut h: History = serde_json::from_value(all).unwrap();
    assert_eq!(whom(&h, "old"), both(&["bob", "dana"]));
    let four = &[
        ("ann", "ann"),
        ("bob", "bob"),
        ("dana", "dana"),
        ("eve", "eve"),
    ];
    takes(&mut h, 2, four);
    assert_eq!(whom(&h, "old"), both(&["bob", "dana"]));
}

/// A chat is found by its id alone: a group cannot have a person's, nor the notes'.
#[test]
fn a_group_does_not_go_by_the_id_of_a_person_or_of_the_notes() {
    let alices = "A".repeat(43);
    for id in [alices.as_str(), crate::NOTE_TO_SELF_PEER, ""] {
        let mut h = anns();
        h.pin_contact("alice", &alices, true);
        let mut epoch = list(0, TWO);
        epoch.group_id = id.into();
        assert!(matches!(
            h.adopt_group_epoch(&epoch),
            GroupEpochOutcome::Refused(kt_log::GroupEpochError::Malformed(_))
        ));
        // One that is here from before is not kept, nor taken over from another device.
        let mut other = anns();
        other.groups.insert(id.into(), h.groups[G].clone());
        h.merge_from(&other);
        assert!(h.group(id).is_none() && h.group(G).is_some());
        let again = History::open(&[7; 32], &other.seal(&[7; 32]));
        assert!(again.group(id).is_none() && again.group(G).is_some());
    }
}

/// A person's or a group's picture that would take too much to draw is none.
#[test]
fn a_picture_that_is_too_large_to_draw_is_not_kept() {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let png = |side: u32| {
        let head = [&b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR"[..], &side.to_be_bytes()];
        let png = [&head.concat()[..], &side.to_be_bytes(), &[8, 6, 0, 0, 0]].concat();
        format!("data:image/png;base64,{}", STANDARD.encode(png))
    };
    assert!(valid_avatar(&png(256)));
    assert!(!valid_avatar(&png(16_383)));
    // (However it is written down.)
    assert!(!valid_avatar(png(16_383).trim_end_matches('=')));
    let mut h = anns();
    h.pin_contact("alice", "alice-key", true);
    h.contacts.get_mut("alice").unwrap().avatar = Some(png(16_383));
    h.groups.get_mut(G).unwrap().avatar = Some(png(16_383));
    h.my_avatar = Some(png(256));
    let h = History::open(&[7; 32], &h.seal(&[7; 32]));
    assert!(h.contacts["alice"].avatar.is_none() && h.groups[G].avatar.is_none());
    assert_eq!(h.my_avatar, Some(png(256)));
}
