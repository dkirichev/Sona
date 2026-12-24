//! Two edits of one message from two devices of its author (`history::edits`): every device ends
//! with the same words, whatever reaches it first.

use super::changes_tests::*;
use super::*;

/// Our laptop's own key (this device is the laptop, see `mine`).
const ME: &str = "my-laptop";
const CAROL: &str = "carol";

/// `edit` as the contact is told it by our device `from`.
fn to_bob(from: &str, edit: &Change) -> InboundEvent {
    InboundEvent::MessageEdited {
        sender_identity_key: from.into(),
        sender_username: CAROL.into(),
        msg_id: edit.msg_id.clone().unwrap(),
        body: edit.body.clone().unwrap(),
        at: edit.at,
    }
}

/// Our contact Bob, who knows us as carol, with the message `a` of ours.
fn bobs() -> History {
    let mut h = History::new();
    h.pin_contact(CAROL, "me", false);
    let ours = vec![device("0", "me"), device("ee", PHONE), device("ab", ME)];
    h.pin_roster(CAROL, 0, 1, "me", ours).unwrap();
    h
}

fn words(h: &History, convo: &str) -> String {
    h.message(convo, "a").expect("the message").body.clone()
}

fn at(body: &str, at: u64) -> Change {
    Change {
        at: Some(at),
        ..Change::edit("a", body)
    }
}

/// The two devices edit without having heard of each other. Each hears of the other's edit
/// after its own was made; Bob hears of them in either order, and a device of his only after the
/// message, or before it.
#[test]
fn of_two_edits_the_later_one_stays_everywhere() {
    for (here, there, stays) in [(10, 20, "there"), (20, 10, "here"), (15, 15, "there")] {
        let (here, there) = (at("here", here), at("there", there));
        // (At the same moment the greater key decides.)
        assert!(PHONE > ME);
        let mut laptop = mine();
        laptop.record(BOB, Direction::Outgoing, "a", "first", 1);
        laptop.edit_local(BOB, &here, ME);
        laptop.apply(&told(PHONE, there.clone(), false));
        assert_eq!(words(&laptop, BOB), stays);

        for bobs_order in [
            [(ME, &here), (PHONE, &there)],
            [(PHONE, &there), (ME, &here)],
        ] {
            for first in [0, 1, 2] {
                let mut bob = bobs();
                let message = || match text("me", "a", "first") {
                    InboundEvent::Message { .. } => text("me", "a", "first"),
                    _ => unreachable!(),
                };
                for (n, (from, edit)) in bobs_order.iter().enumerate() {
                    if n == first {
                        bob.apply(&message());
                    }
                    bob.apply(&to_bob(from, edit));
                    bob = reopened(&bob);
                }
                if first == 2 {
                    bob.apply(&message());
                }
                assert_eq!(words(&bob, "me"), stays, "{bobs_order:?}, message {first}");
                assert!(bob.early_changes.is_empty());
            }
        }
    }
}

/// Edited here with the other device's edit in view: this one is the later, also by a clock
/// that is an hour behind the other's.
#[test]
fn an_edit_of_an_edit_is_the_later_one_by_any_clock() {
    let mut h = mine();
    h.record(BOB, Direction::Outgoing, "a", "first", 1);
    let ahead = h.new_edit(BOB, "a", "").at.unwrap() + 3_600_000;
    let theirs = at("there", ahead);
    h.apply(&told(PHONE, theirs.clone(), false));
    let ours = h.new_edit(BOB, "a", "then here");
    assert_eq!(ours.at, Some(ahead + 1));
    assert!(h.edit_local(BOB, &ours, ME));
    assert_eq!(words(&h, BOB), "then here");
    assert_eq!(h.last_edit(BOB, "a"), Some(ours.clone()));
    let mut bob = bobs();
    bob.apply(&text("me", "a", "first"));
    bob.apply(&to_bob(ME, &ours));
    bob.apply(&to_bob(PHONE, &theirs));
    assert_eq!(words(&bob, "me"), "then here");
}

/// One that does not say when it was made replaces what is there, as it always did; what says so
/// is not thrown over by it for good.
#[test]
fn an_edit_without_a_time_replaces_what_is_there() {
    let mut h = bobs();
    h.apply(&text("me", "a", "first"));
    let bare = Change::edit("a", "bare");
    h.apply(&to_bob(PHONE, &at("ten", 10)));
    h.apply(&to_bob("me", &bare));
    assert_eq!(words(&h, "me"), "bare");
    h.apply(&to_bob(ME, &at("nine", 9)));
    assert_eq!(words(&h, "me"), "bare");
    h.apply(&to_bob(ME, &at("eleven", 11)));
    assert_eq!(words(&h, "me"), "eleven");
}

/// Deleted on one device, edited on the other: it is deleted, whichever is heard of first, and
/// also if neither can be applied yet.
#[test]
fn a_deletion_is_stronger_than_an_edit() {
    let edit = to_bob(PHONE, &at("better", u64::MAX));
    for from in ["me", PHONE] {
        let gone = deleted(from, "a");
        let message = text("me", "a", "first");
        for order in [
            [&message, &gone, &edit],
            [&message, &edit, &gone],
            [&gone, &edit, &message],
            [&edit, &gone, &message],
            [&gone, &message, &edit],
            [&edit, &message, &gone],
        ] {
            let mut h = bobs();
            for event in order {
                h.apply(event);
                h = reopened(&h);
            }
            assert!(h.messages("me").is_empty(), "{from}: {order:?}");
            assert!(h.early_changes.is_empty());
        }
    }
}

/// In a group too, also when the edits wait because nobody knows yet whose device they are from.
#[test]
fn of_two_edits_in_a_group_the_later_one_stays() {
    use super::held_tests::{answers, bob_reads, look, said, shown, with_laptop};
    let edited = |device: &str, body: &str, at| InboundEvent::GroupMessageEdited {
        sender_identity_key: device.into(),
        group_id: "g".into(),
        msg_id: "one".into(),
        body: body.into(),
        at: Some(at),
    };
    let both = [
        edited("carol-laptop", "on the laptop", 20),
        edited("carol", "on the phone", 10),
    ];
    for order in [[0, 1], [1, 0]] {
        let mut h = bob_reads();
        h.apply_at(&said("carol-laptop", "one", 100_000), 100_000);
        for n in order {
            h.apply_at(&both[n], 100_001);
        }
        assert_eq!(shown(&h), []);
        let mut h = reopened(&h);
        let found = answers(&[("carol", with_laptop("carol"))]);
        look(&mut h, &found, 100_005);
        assert_eq!(
            shown(&h),
            [("carol".to_string(), "on the laptop".to_string())]
        );
        // Another edit made here with that one in view is later.
        let next = h.new_group_edit("g", "one", "x");
        assert!(next.at > Some(20));
    }
}

/// What this build writes, the one before reads, and the other way round.
#[test]
fn the_time_of_an_edit_is_left_out_where_there_is_none() {
    let bare = serde_json::to_string(&Change::edit("a", "x")).unwrap();
    assert_eq!(bare, r#"{"msg_id":"a","body":"x"}"#);
    let mut h = mine();
    h.record(BOB, Direction::Outgoing, "a", "first", 1);
    h.edit_local(BOB, &Change::edit("a", "x"), ME);
    assert!(!serde_json::to_string(&h).unwrap().contains("edited_at"));
}
