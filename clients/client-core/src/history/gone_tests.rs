//! Who counts as gone from a group, and who does not: Ann's history of a group she signs for.

use super::super::claims_tests::{learn, own, roster};
use super::super::known_names_tests::{list, listed};
use super::*;

const G: &str = "g";
type Row<'a> = (&'a str, &'a str);
const FOUR: &[Row] = &[
    ("ann", "ann"),
    ("bob", "bob"),
    ("dana", "dana"),
    ("eve", "eve"),
];

/// Bob's, who is in the group with Ann, Dana and Eve. Dana has a tablet too.
fn bobs() -> History {
    let mut h = History::new();
    h.set_self_primary_key("bob");
    learn(
        &mut h,
        "bob",
        &roster(0, 0, &[own("0", "bob"), own("t", "bobs-tablet")]),
    );
    let danas = [own("0", "dana"), own("t", "danas-tablet")];
    learn(&mut h, "dana", &roster(0, 0, &danas));
    listed(&mut h, 0, FOUR);
    h
}

fn gone(h: &History) -> Vec<String> {
    let gone = h.gone_from_group(G).members;
    gone.into_iter().map(|m| m.username).collect()
}

fn whose(h: &History, device: &str) -> Option<String> {
    h.gone_with_device(G, device).map(|m| m.username)
}

#[test]
fn whom_the_admin_takes_off_is_gone_with_every_device_until_let_in_again() {
    let mut h = bobs();
    assert!(gone(&h).is_empty());
    listed(&mut h, 1, &[FOUR[0], FOUR[1], FOUR[3]]);
    assert_eq!(gone(&h), ["dana"]);
    assert_eq!(whose(&h, "dana").as_deref(), Some("dana"));
    assert_eq!(whose(&h, "danas-tablet").as_deref(), Some("dana"));
    for still in ["ann", "bob", "bobs-tablet", "eve", "a-stranger"] {
        assert_eq!(whose(&h, still), None, "{still}");
    }
    // Kept through a restart, and through a list about somebody else.
    let mut h: History = serde_json::from_str(&serde_json::to_string(&h).unwrap()).unwrap();
    listed(&mut h, 2, &[FOUR[0], FOUR[1], FOUR[3], ("finn", "finn")]);
    assert_eq!(gone(&h), ["dana"]);
    listed(&mut h, 3, FOUR);
    assert!(gone(&h).is_empty(), "let in again");
    assert_eq!(whose(&h, "danas-tablet"), None);
}

#[test]
fn whoever_leaves_is_gone() {
    let mut h = bobs();
    h.apply(&InboundEvent::GroupMemberLeft {
        sender_identity_key: "danas-tablet".into(),
        group_id: G.into(),
        epoch: Some(0),
    });
    assert_eq!(gone(&h), ["dana"]);
    assert_eq!(whose(&h, "danas-tablet").as_deref(), Some("dana"));
}

/// Dana goes by another name, has another key, or both; a list has one of her devices as the
/// account now; it also has somebody nobody here can place. None of them is a removal.
#[test]
fn a_member_with_another_name_or_key_is_not_gone() {
    let with = |dana: Row<'static>| [FOUR[0], FOUR[1], dana, FOUR[3]];
    for (dana, knows) in [
        (("dana.k", "dana"), false),
        (("dana", "dana-new"), false),
        (("dana.k", "danas-tablet"), false),
        (("dana.k", "dana-new"), false), // and nothing says that it is she
        (("dana.k", "dana-new"), true),
    ] {
        let mut h = bobs();
        h.hold_names(&[G]);
        if knows {
            h.note_handed_on("dana", "dana-new");
        }
        listed(&mut h, 1, &with(dana));
        assert!(gone(&h).is_empty(), "{dana:?}, known: {knows}");
        assert_eq!(whose(&h, "dana"), None, "{dana:?}, known: {knows}");
        assert_eq!(whose(&h, "danas-tablet"), None, "{dana:?}, known: {knows}");
    }
}

#[test]
fn old_lists_newcomers_and_groups_not_here_take_nobody_out() {
    let mut h = bobs();
    assert!(h.gone_from_group("another").members.is_empty());
    assert_eq!(h.gone_with_device("another", "dana"), None);
    listed(
        &mut h,
        1,
        &[FOUR[0], FOUR[1], FOUR[2], FOUR[3], ("finn", "finn")],
    );
    assert!(gone(&h).is_empty(), "somebody was added");
    // The one it has once more, and one from before: not taken.
    for (seq, members) in [(1, &FOUR[..2]), (0, &FOUR[..2])] {
        let refused = h.adopt_group_epoch(&list(seq, members));
        assert!(matches!(refused, GroupEpochOutcome::Refused(_)));
        assert!(gone(&h).is_empty(), "list {seq}");
    }
    assert_eq!(h.why_out_ourselves(G), None);
}

/// Taken off, or left on another device of ours: with the words the group's thread has.
#[test]
fn why_we_are_out_ourselves() {
    let mut h = bobs();
    listed(&mut h, 1, &[FOUR[0], FOUR[2], FOUR[3]]);
    assert_eq!(
        h.why_out_ourselves(G),
        Some("You were removed from the group")
    );
    assert!(gone(&h).is_empty(), "nobody else is");
    listed(&mut h, 2, FOUR);
    assert_eq!(h.why_out_ourselves(G), None);
    h.apply(&InboundEvent::GroupMemberLeft {
        sender_identity_key: "bobs-tablet".into(),
        group_id: G.into(),
        epoch: Some(2),
    });
    assert_eq!(h.why_out_ourselves(G), Some("You left the group"));
    // Our account under another key of ours: nothing happened.
    let mut h = bobs();
    listed(
        &mut h,
        1,
        &[FOUR[0], ("bob", "bobs-tablet"), FOUR[2], FOUR[3]],
    );
    assert_eq!(h.why_out_ourselves(G), None);
}
