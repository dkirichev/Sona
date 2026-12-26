//! Something is put down for a group, and before it is told the others did something too: what
//! each of the two becomes. Ann's history; the group is hers.

use super::super::claims_tests::{learn, own, reopened, roster};
use super::super::known_names_tests::list;
use super::*;

const G: &str = "g";
const PICTURE: &str = "data:image/png;base64,iVBORw0KGgo=";
const OTHER: &str = "data:image/png;base64,iVBORw0KGgoAAAA=";

type Members<'a> = &'a [(&'a str, &'a str)];
const THREE: Members = &[("ann", "ann"), ("bob", "bob"), ("dana", "dana")];

fn anns() -> History {
    let mut h = History::new();
    h.set_self_primary_key("ann");
    h.set_request_prefs(false, true);
    let ours = [own("0", "ann"), own("t", "tablet")];
    learn(&mut h, "ann", &roster(0, 0, &ours));
    assert!(matches!(
        h.adopt_group_epoch(&list(0, THREE)),
        GroupEpochOutcome::Created
    ));
    h.set_group_name(G, "walks");
    h.record_group_message(G, "bob", "m", "hi", 1, None, None);
    h
}

fn left(h: &mut History, device: &str) {
    h.apply(&InboundEvent::GroupMemberLeft {
        sender_identity_key: device.into(),
        group_id: G.into(),
        epoch: None,
    });
}

/// Whom each thing that is put down is for.
fn whom(h: &History) -> Vec<Vec<String>> {
    let its = h.group_changes_in(G);
    let to = |c: &PendingGroupChange| c.to.iter().map(|m| m.identity_key.clone()).collect();
    its.iter().map(to).collect()
}

fn members(h: &History) -> Vec<&str> {
    let all = h.group(G).unwrap().members.iter();
    all.map(|m| m.identity_key.as_str()).collect()
}

/// The settings of the group, as one of them is changed here (`mine`) or by `device`.
fn set(h: &mut History, which: &str, device: Option<&str>) {
    let mine = device.is_none();
    let sender_identity_key = device.unwrap_or_default().to_string();
    let group_id = G.to_string();
    let news = match (which, mine) {
        ("name", true) => {
            h.rename_group(G, "runs");
            GroupNews::Renamed { name: "runs" }
        }
        ("timer", true) => {
            h.set_group_timer(G, Some(60));
            GroupNews::Timer { secs: Some(60) }
        }
        ("picture", true) => {
            h.set_group_avatar(G, Some(PICTURE.into()));
            GroupNews::Picture
        }
        (_, true) => {
            h.set_group_msg_pinned(G, "m", true);
            GroupNews::Pinned {
                msg_id: "m",
                pin: true,
            }
        }
        (which, false) => {
            h.apply(&match which {
                "name" => InboundEvent::GroupRenamed {
                    sender_identity_key,
                    group_id,
                    name: "swims".into(),
                    at: None,
                },
                "timer" => InboundEvent::GroupTimerUpdate {
                    sender_identity_key,
                    group_id,
                    disappearing_secs: Some(3600),
                    at: None,
                },
                "picture" => InboundEvent::GroupAvatarUpdate {
                    sender_identity_key,
                    group_id,
                    avatar: Some(OTHER.into()),
                    at: None,
                },
                _ => InboundEvent::GroupMessagePinned {
                    sender_identity_key,
                    group_id,
                    msg_id: "m".into(),
                    pin: false,
                    at: None,
                },
            });
            return;
        }
    };
    h.tell_group(G, news, 1);
}

fn settings(h: &History) -> (String, Option<u64>, Option<String>, bool) {
    let g = h.group(G).unwrap();
    let pinned = g.messages.iter().any(|m| m.pinned);
    (
        g.name.clone(),
        g.disappearing_secs,
        g.avatar.clone(),
        pinned,
    )
}

/// The same setting is changed here and by somebody else, or on our other device. The last one
/// told is what everybody has: ours if nobody has heard of it yet, else theirs, and then nobody
/// gets ours any more.
#[test]
fn of_two_changes_of_a_setting_the_last_one_told_stands() {
    let mut mine = anns();
    let mut theirs = anns();
    let all = ["name", "timer", "picture", "pin"];
    for which in all {
        set(&mut mine, which, None);
        set(&mut theirs, which, Some("bob"));
    }
    let (mine, theirs) = (settings(&mine), settings(&theirs));
    for other in ["bob", "tablet"] {
        let mut h = anns();
        all.iter().for_each(|which| set(&mut h, which, None));
        assert!(h.group_waits_to_read(G));
        let mut h = reopened(&h, false);
        all.iter().for_each(|which| set(&mut h, which, Some(other)));
        assert_eq!(settings(&h), mine, "{other}");
        assert_eq!(h.group_changes_in(G).len(), 4);
        // Everybody has them but a device of Dana's without keys.
        let waits = || vec![("mailbox".to_string(), "dana-tablet".to_string())];
        for c in h.group_changes_in(G) {
            let bobs = vec![("bobs".to_string(), "bob".to_string())];
            h.group_change_told(&c.id, bobs, waits(), true, vec![c.to[2].clone()]);
        }
        assert!(!h.group_waits_to_read(G));
        all.iter().for_each(|which| set(&mut h, which, Some(other)));
        assert_eq!(settings(&h), theirs, "{other}");
        assert!(h.group_changes_in(G).is_empty(), "she gets the old one");
    }
}

/// Eli is let in, and Bob leaves before anybody has heard of that. Bob is told nothing more, and
/// the list wants another one after it, without him.
#[test]
fn who_left_is_told_nothing_more_and_not_taken_back_in() {
    let mut h = anns();
    let with_eli = [THREE, &[("eli", "eli")]].concat();
    h.hand_on_epoch(&list(1, &with_eli), 1).unwrap();
    h.rename_group(G, "runs");
    h.tell_group(G, GroupNews::Renamed { name: "runs" }, 1);
    assert!(h.group_waits_to_read(G) && !h.list_has_who_left(G));
    let all = ["ann", "bob", "dana", "eli"];
    assert_eq!(whom(&h), [all, all]);
    left(&mut h, "bob");
    let mut h = reopened(&h, false);
    let rest = ["ann", "dana", "eli"];
    assert_eq!(whom(&h), [rest, rest]);
    assert!(h.list_has_who_left(G));
    let mut two = h.clone();

    // Signed without him: that is all.
    let without = [("ann", "ann"), ("dana", "dana"), ("eli", "eli")];
    h.hand_on_epoch(&list(2, &without), 2).unwrap();
    assert!(!h.list_has_who_left(G));
    assert_eq!(whom(&h), [rest, rest, rest]);

    // He is let in again, on purpose: he stays, and gets the list that says so and no other.
    let again = [&without[..], &[("bob", "bob")]].concat();
    h.hand_on_epoch(&list(3, &again), 3).unwrap();
    assert!(!h.list_has_who_left(G));
    assert_eq!(members(&h), ["ann", "dana", "eli", "bob"]);
    assert_eq!(whom(&h)[..3], [rest, rest, rest]);
    assert_eq!(whom(&h)[3], ["ann", "dana", "eli", "bob"]);

    // Dana leaves too: one list for both.
    left(&mut two, "dana");
    assert!(two.list_has_who_left(G));
    assert_eq!(whom(&two), [["ann", "eli"], ["ann", "eli"]]);
    let rest = [("ann", "ann"), ("eli", "eli")];
    two.hand_on_epoch(&list(2, &rest), 2).unwrap();
    assert!(!two.list_has_who_left(G));
    // Once a list is told it is what everybody has: nothing to follow it.
    for c in two.group_changes_in(G) {
        two.group_change_told(&c.id, Vec::new(), Vec::new(), true, Vec::new());
    }
    left(&mut two, "eli");
    assert!(!two.list_has_who_left(G) && two.group_changes_in(G).is_empty());
}

/// Whoever we took off the list left by themselves meanwhile: they do not have the group any more,
/// and hear of neither. The same under a key they have handed on to another device.
#[test]
fn who_was_taken_off_and_left_as_well_is_not_told_either() {
    for key in ["bob", "bobs-laptop"] {
        let mut h = anns();
        if key != "bob" {
            h.note_handed_on("bob", key);
        }
        let without = [("ann", "ann"), ("dana", "dana")];
        h.hand_on_epoch(&list(1, &without), 1).unwrap();
        assert_eq!(whom(&h), [["ann", "dana", "bob"]]);
        left(&mut h, key);
        assert_eq!(whom(&h), [["ann", "dana"]], "{key}");
        assert!(!h.list_has_who_left(G));
        // A stranger's word changes nothing.
        left(&mut h, "mallory");
        assert_eq!(whom(&h), [["ann", "dana"]]);
    }
}

/// A list that has Bob under the key he handed his account on to, and he leaves on either device.
#[test]
fn who_left_is_found_by_the_key_of_now() {
    for device in ["bob", "bobs-laptop"] {
        let mut h = anns();
        h.note_handed_on("bob", "bobs-laptop");
        let his = [own("0", "bobs-laptop"), own("t", "bob")];
        learn(&mut h, "bobby", &roster(1, 1, &his));
        let now = [("ann", "ann"), ("bobby", "bobs-laptop"), ("dana", "dana")];
        h.hand_on_epoch(&list(1, &now), 1).unwrap();
        assert_eq!(whom(&h), [["ann", "bobs-laptop", "dana", "bob"]]);
        left(&mut h, device);
        assert_eq!(whom(&h), [["ann", "dana"]], "{device}");
    }
}

/// We leave on the tablet while this device still has a list to tell, which has us in it: the
/// others hear that we left after it.
#[test]
fn we_left_on_another_device_with_a_list_still_to_tell() {
    let mut h = anns();
    left(&mut h.clone(), "tablet");
    let without = [("ann", "ann"), ("dana", "dana")];
    h.hand_on_epoch(&list(1, &without), 1).unwrap();
    let mut told = h.clone();
    left(&mut h, "tablet");
    let its = h.group_changes_in(G);
    let last = its.last().unwrap().payload();
    assert_eq!(its.len(), 2);
    assert!(matches!(last, Some(ChatPayload::GroupLeave { .. })));
    assert!(h.group(G).unwrap().left && !h.list_has_who_left(G));
    // Told already: theirs was after that.
    let id = told.group_changes_in(G)[0].id.clone();
    told.group_change_told(&id, Vec::new(), Vec::new(), true, Vec::new());
    left(&mut told, "tablet");
    assert!(told.group_changes_in(G).is_empty());
}

fn carried(h: &History) -> Vec<(String, Option<u64>, Option<String>)> {
    let its = h.group_changes_in(G).into_iter();
    its.map(|c| match c.payload().unwrap() {
        ChatPayload::GroupRoster {
            name,
            disappearing_secs,
            avatar,
            ..
        } => (name, disappearing_secs, avatar),
        ChatPayload::GroupAvatar { avatar, .. } => ("picture".into(), None, avatar),
        ChatPayload::GroupLeave { .. } => ("left".into(), None, None),
        other => panic!("{other:?}"),
    })
    .collect()
}

/// Eli is let in, and then Bob renames the group and sets its timer and picture: Eli gets the group
/// as it is when the list is sealed.
#[test]
fn who_is_let_in_gets_the_group_as_it_is_when_the_list_goes_out() {
    let mut h = anns();
    let with_eli = [THREE, &[("eli", "eli")]].concat();
    h.hand_on_epoch(&list(1, &with_eli), 1).unwrap();
    let mut gone = h.clone();
    for which in ["name", "timer", "picture"] {
        set(&mut h, which, Some("bob"));
    }
    let now = ("swims".to_string(), Some(3600), Some(OTHER.to_string()));
    h.lists_as_of_now(G, 2);
    assert_eq!(carried(&h), std::slice::from_ref(&now));

    // A picture there is no room for goes right behind the list, to who is in it, and is no change
    // of ours: another one takes its place.
    let large = |c: char| {
        format!(
            "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB{}",
            c.to_string().repeat(33_000)
        )
    };
    h.tell_group(G, GroupNews::Left, 2);
    for c in ['A', 'B'] {
        h.apply(&InboundEvent::GroupAvatarUpdate {
            sender_identity_key: "bob".into(),
            group_id: G.into(),
            avatar: Some(large(c)),
            at: None,
        });
        h.lists_as_of_now(G, 2);
        let apart = ("picture".to_string(), None, Some(large(c)));
        let list = ("swims".to_string(), Some(3600), None);
        let left = ("left".to_string(), None, None);
        assert!(carried(&h) == [list, apart, left], "{c}");
    }
    // The list is out, but for a device without keys: the picture is not put down again.
    let list = h.group_changes_in(G)[0].clone();
    let waits = vec![("mailbox".to_string(), "dana-tablet".to_string())];
    h.group_change_told(&list.id, Vec::new(), waits, true, list.to);
    let picture = h.group_changes_in(G)[1].id.clone();
    h.group_change_done(&picture);
    h.lists_as_of_now(G, 3);
    assert_eq!(carried(&h).len(), 2);

    // Of a group that is gone from here, as it was.
    gone.delete_group(G);
    gone.lists_as_of_now(G, 2);
    assert_eq!(carried(&gone), [("walks".to_string(), Some(0), None)]);
}

/// Dana was taken off the group and is let in again later: she has the name, the timer and the
/// picture it has now, or none. A list that finds her in the group changes none of that.
#[test]
fn who_is_let_in_again_has_the_group_as_it_is_now() {
    let mut h = History::new();
    h.set_self_primary_key("dana");
    h.set_request_prefs(false, true);
    let mut told = |seq, members: Members, name: &str, secs, picture: Option<&str>| {
        h.apply(&InboundEvent::GroupRosterUpdate {
            sender_identity_key: "ann".into(),
            epoch: list(seq, members),
            name: name.into(),
            disappearing_secs: Some(secs),
            avatar: picture.map(str::to_string),
            beside: None,
        });
        let (name, secs, picture, _) = settings(&h);
        (name, secs, picture, h.group(G).unwrap().left)
    };
    let is = |name: &str, secs, picture: Option<&str>, left| {
        (name.to_string(), secs, picture.map(str::to_string), left)
    };
    let (one, other) = (Some(PICTURE), Some(OTHER));
    let walks = |left| is("walks", None, one, left);
    let swims = is("swims", Some(3600), other, false);
    assert_eq!(told(0, THREE, "walks", 0, one), walks(false));
    assert_eq!(told(1, &THREE[..2], "runs", 60, other), walks(true));
    assert_eq!(told(2, THREE, "swims", 3600, other), swims);
    assert_eq!(told(3, THREE, "walks", 0, None), swims);
    told(4, &THREE[..2], "runs", 60, other);
    let bare = is("walks", None, None, false);
    assert_eq!(told(5, THREE, "walks", 0, None), bare);
}
