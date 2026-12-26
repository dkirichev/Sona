//! Leaves and lists that cross, in any order (`history::leaves`).

use super::super::circle_tests::{ann_signs, Circle, G};
use super::super::known_names_tests::list;
use super::*;

const IN_IT: [&str; 5] = ["ann", "ann-tablet", "bob", "bob-tablet", "dana"];

/// Bob leaves on his phone and is let in again: both his devices are in the group again, though the
/// phone had deleted it and the tablet showed it as left.
#[test]
fn let_in_again_all_devices_of_who_left_are_back() {
    for restart in [false, true] {
        let mut c = Circle::of(&["ann", "bob", "dana"], &[]);
        c.leave("bob");
        c.settle();
        for device in ["bob", "bob-tablet"] {
            assert!(!c.is_in(device), "{device} left");
        }
        for device in ["ann", "ann-tablet", "dana"] {
            assert!(!c.members(device).contains(&"bob".to_string()), "{device}");
        }
        if restart {
            IN_IT.iter().for_each(|device| c.reopen(device));
        }
        c.change_members("bob", true);
        c.settle();
        for device in IN_IT {
            assert!(c.is_in(device), "{device}, restart {restart}");
            assert!(c.members(device).contains(&"bob".to_string()), "{device}");
        }
    }
}

/// A list signed before its admin heard that Bob left does not bring him back, in whatever order
/// the two arrive, and the list the admin signs by itself behind that has him no more.
#[test]
fn a_list_that_crossed_a_leave_brings_nobody_back() {
    for list_first in [true, false] {
        let mut c = Circle::of(&["ann", "bob", "dana"], &[]);
        c.leave("bob");
        c.tell("bob");
        c.change_members("eli", true);
        c.tell("ann");
        let order = match list_first {
            true => ["ann", "bob"],
            false => ["bob", "ann"],
        };
        for to in ["dana", "ann-tablet", "bob-tablet", "bob"] {
            for from in order {
                c.all_from(to, from);
            }
            // At once, before the admin's device has put anything right.
            let bobs = to.starts_with("bob");
            assert!(!bobs || !c.is_in(to), "{to}");
            assert!(bobs || !c.members(to).contains(&"bob".to_string()), "{to}");
        }
        c.settle();
        for device in ["ann", "ann-tablet", "dana", "eli"] {
            let members = c.members(device);
            assert!(
                !members.contains(&"bob".to_string()),
                "{device}: {members:?}"
            );
            assert!(
                members.contains(&"eli".to_string()),
                "{device}: {members:?}"
            );
        }
        assert!(!c.is_in("bob") && !c.is_in("bob-tablet"));
        // The signed list has him no more either: nobody of an older build has him by it.
        let ann = c.devices["ann"].group(G).unwrap();
        assert!(ann.leaves.is_empty());
    }
}

/// The leave is read here while a list with whoever left on it is signed, and still to be told.
#[test]
fn a_leave_read_while_the_new_list_waits_is_not_undone_by_it() {
    let mut c = Circle::of(&["ann", "bob", "dana"], &[]);
    c.leave("dana");
    c.tell("dana");
    c.change_members("eli", true);
    c.all_from("ann", "dana");
    assert!(!c.members("ann").contains(&"dana".to_string()));
    c.settle();
    for device in ["ann", "ann-tablet", "bob", "bob-tablet", "eli"] {
        let members = c.members(device);
        assert!(
            !members.contains(&"dana".to_string()),
            "{device}: {members:?}"
        );
    }
    assert!(!c.is_in("dana"));
}

/// A second leave after being let in again counts, and the first one, arriving late, does not.
#[test]
fn a_leave_from_before_being_let_in_again_does_not_count() {
    let mut c = Circle::of(&["ann", "bob", "dana"], &[]);
    c.leave("dana");
    c.tell("dana");
    let late = c.under_way[&("bob".to_string(), "dana".to_string())].clone();
    c.settle();
    c.change_members("dana", true);
    c.settle();
    assert!(c.is_in("dana"));
    let way = ("bob".to_string(), "dana".to_string());
    c.under_way.insert(way, late);
    c.all_from("bob", "dana");
    assert!(c.members("bob").contains(&"dana".to_string()));
    c.leave("dana");
    c.settle();
    assert!(!c.members("bob").contains(&"dana".to_string()));
    assert!(!c.is_in("dana"));
}

/// A leave with a number no list will reach is one without a number: whoever sent it is out, and
/// can be let in again.
#[test]
fn who_left_with_a_list_that_cannot_be_is_let_in_again() {
    for epoch in [Some(u64::MAX), Some(5_000), None] {
        let mut c = Circle::of(&["ann", "bob", "dana"], &[]);
        let gone = InboundEvent::GroupMemberLeft {
            sender_identity_key: "dana".into(),
            group_id: G.into(),
            epoch,
        };
        for device in ["ann", "bob"] {
            c.at(device).apply(&gone);
            assert!(!c.members(device).contains(&"dana".to_string()));
        }
        c.change_members("dana", true);
        c.settle();
        for device in ["ann", "bob", "dana"] {
            let members = c.members(device);
            assert!(members.contains(&"dana".to_string()), "{device}, {epoch:?}");
        }
    }
}

/// Ann, the admin, adds Eli without a network and leaves the group; Dana left meanwhile. One more
/// list is signed behind the first, without Dana, and Ann leaves with that one.
#[test]
fn an_admin_who_left_too_still_signs_a_list_without_who_left() {
    let mut c = Circle::of(&["ann", "bob", "dana"], &[]);
    c.change_members("eli", true);
    c.leave("ann");
    c.leave("dana");
    c.tell("dana");
    assert!(
        c.devices["ann"].list_to_follow(G).is_none(),
        "not heard yet"
    );
    c.all_from("ann", "dana");
    let (admin, members) = c.devices["ann"]
        .list_to_follow(G)
        .expect("a list to follow");
    assert_eq!((admin.epoch_seq, admin.admin_key), (1, ann_signs()));
    let members: Vec<(&str, &str)> = members
        .iter()
        .map(|m| (&*m.username, &*m.identity_key))
        .collect();
    let mut names: Vec<&str> = members.iter().map(|m| m.0).collect();
    names.sort();
    assert_eq!(names, ["ann", "bob", "eli"]);
    assert!(c.at("ann").follow_list(&list(2, &members), 1));
    assert!(c.devices["ann"].list_to_follow(G).is_none(), "once");
    c.settle();
    for device in ["bob", "bob-tablet", "eli"] {
        let mut members = c.members(device);
        members.sort();
        assert_eq!(members, ["bob", "eli"], "{device}");
    }
    assert!(!c.is_in("ann") && !c.is_in("ann-tablet") && !c.is_in("dana"));
}

/// An admin of v0.1.75, whose lists do not say since when anybody is in the group; and a member of
/// that version, whose leave does not say with which list.
#[test]
fn with_older_builds_it_is_as_it_was_or_better() {
    // Her leave has a number: a later list lets her in again on all of her devices.
    let mut c = Circle::of(&["ann", "bob", "dana"], &["ann", "ann-tablet"]);
    c.leave("bob");
    c.settle();
    assert!(!c.is_in("bob") && !c.is_in("bob-tablet"));
    c.change_members("bob", true);
    c.settle();
    assert!(c.is_in("bob") && c.is_in("bob-tablet"));

    // An older member's has none: whoever hears it takes it to be from the list that is here.
    let mut c = Circle::of(&["ann", "bob", "dana"], &["dana"]);
    c.leave("dana");
    c.settle();
    for device in ["ann", "ann-tablet", "bob", "bob-tablet"] {
        assert!(!c.members(device).contains(&"dana".to_string()), "{device}");
    }
    c.change_members("dana", true);
    c.settle();
    for device in IN_IT {
        assert!(c.members(device).contains(&"dana".to_string()), "{device}");
    }
}

/// An admin of v0.1.75 lets Bob in again, and the next list is signed by a device of this build. Dana
/// has only his leave and that last list: he is in.
#[test]
fn who_an_older_admin_let_in_is_in_by_the_next_list_too() {
    let mut c = Circle::of(&["ann", "bob", "dana"], &["ann"]);
    c.leave("bob");
    c.settle();
    c.change_members("bob", true);
    c.tell("ann");
    c.under_way.remove(&("dana".into(), "ann".into())); // still on its way
    c.settle();
    let sees = |c: &Circle, who: &str| c.members(who).contains(&"bob".to_string());
    assert!(sees(&c, "bob"), "he is back");
    assert!(!sees(&c, "dana"));
    // What the tablet, of this build, would say beside the list after it.
    let people = [("ann", "ann"), ("bob", "bob"), ("dana", "dana")];
    let his = c.devices["ann"].group_admin(G).unwrap().epoch_seq;
    let next = list(his + 1, &people);
    let beside = c.devices["ann-tablet"].beside_of(&next);
    assert_eq!(beside.since, [0, his, 0]);
    c.at("dana").apply(&InboundEvent::GroupRosterUpdate {
        sender_identity_key: "ann".into(),
        epoch: next,
        name: "walks".into(),
        disappearing_secs: Some(0),
        avatar: None,
        beside: Some(beside),
    });
    assert!(sees(&c, "dana"));
}

/// Dana renames the group when she knows that Bob has left. The list that lets Eli in crossed his
/// leave and still has him: she tells Eli of the name, and Bob nothing more.
#[test]
fn who_is_on_a_list_that_crossed_their_leave_is_told_nothing() {
    let mut c = Circle::of(&["ann", "bob", "dana"], &[]);
    c.leave("bob");
    c.tell("bob");
    c.all_from("dana", "bob");
    let h = c.at("dana");
    assert!(h.rename_group(G, "hers"));
    assert!(h.tell_group(G, GroupNews::Renamed { name: "hers" }, 1));
    c.change_members("eli", true);
    c.tell("ann");
    c.all_from("dana", "ann");
    c.tell("dana");
    let told = |to: &str| {
        let way = (to.to_string(), "dana".to_string());
        c.under_way.get(&way).map_or(0, |posts| posts.len())
    };
    assert_eq!((told("eli"), told("bob"), told("bob-tablet")), (1, 0, 0));
}

/// What goes beside a list counts only from the device that signs the lists. From the admin's: Bob,
/// who left, is in the group since before that, and stays out; or since this list, and is back. From
/// anybody else's it is as if the list came without: then a later one than he left with has him.
#[test]
fn what_is_beside_a_list_counts_from_the_admins_device_only() {
    for (from, since, back) in [("ann", 0, false), ("ann", 1, true), ("dana", 0, true)] {
        let mut c = Circle::of(&["ann", "bob", "dana"], &[]);
        let h = c.at("bob-tablet");
        h.apply(&InboundEvent::GroupMemberLeft {
            sender_identity_key: "bob".into(),
            group_id: G.into(),
            epoch: Some(0),
        });
        assert!(!c.is_in("bob-tablet"));
        let people = [("ann", "ann"), ("bob", "bob"), ("dana", "dana")];
        c.at("bob-tablet").apply(&InboundEvent::GroupRosterUpdate {
            sender_identity_key: from.into(),
            epoch: list(1, &people),
            name: "walks".into(),
            disappearing_secs: Some(0),
            avatar: None,
            beside: Some(Beside {
                since: vec![0, since, 0],
                set: SetTimes::default(),
            }),
        });
        assert_eq!(c.is_in("bob-tablet"), back, "{from}, {since}");
    }
}

/// A history of v0.1.75 that shows a group as left opens, and stays left by the list it had; it has
/// no number, so only a list that says he was let in again brings him back.
#[test]
fn a_group_left_with_an_older_build_is_back_when_the_list_says_so() {
    for said in [true, false] {
        let mut c = Circle::of(&["ann", "bob", "dana"], &[]);
        let h = c.at("bob-tablet");
        h.groups.get_mut(G).unwrap().left = true;
        c.reopen("bob-tablet");
        let people = [("ann", "ann"), ("bob", "bob"), ("dana", "dana")];
        let beside = said.then(|| Beside {
            since: vec![0, 1, 0],
            set: SetTimes::default(),
        });
        c.at("bob-tablet").apply(&InboundEvent::GroupRosterUpdate {
            sender_identity_key: "ann".into(),
            epoch: list(1, &people),
            name: "walks".into(),
            disappearing_secs: Some(0),
            avatar: None,
            beside,
        });
        assert_eq!(c.is_in("bob-tablet"), said);
    }
}

/// How many groups we left are remembered has an end, and the last ones are.
#[test]
fn only_so_many_left_groups_are_remembered() {
    let mut c = Circle::of(&["ann", "bob", "dana"], &[]);
    let h = c.at("dana");
    h.left_groups = (0..LEFT_KEPT)
        .map(|n| LeftGroup {
            group_id: format!("g{n}"),
            epoch: 0,
            admin_key: ann_signs(),
        })
        .collect();
    c.leave("dana");
    let left = &c.devices["dana"].left_groups;
    assert_eq!(left.len(), LEFT_KEPT);
    assert_eq!(left.last().unwrap().group_id, G);
    assert_eq!(left[0].group_id, "g1");
}

/// `device` leaves and deletes the group, as its user has it do: what its other device is told of
/// the deletion, which goes there on a way of its own.
fn leave_and_delete(c: &mut Circle, device: &str) -> InboundEvent {
    let h = c.at(device);
    assert!(h.tell_group(G, GroupNews::Left, 1));
    h.delete_group_here(G);
    let gone = h.setting(&format!("group_gone {G}")).cloned();
    let news = OwnNews {
        set: gone.into_iter().collect(),
        ..OwnNews::default()
    };
    InboundEvent::SelfNews {
        sender_identity_key: device.into(),
        news,
    }
}

/// What arrives at Bob's tablet: that his phone deleted the group, what the phone tells the group
/// (that he left), and what Ann does.
const WAYS: [[&str; 3]; 6] = [
    ["gone", "ann", "bob"],
    ["gone", "bob", "ann"],
    ["bob", "gone", "ann"],
    ["ann", "gone", "bob"],
    ["ann", "bob", "gone"],
    ["bob", "ann", "gone"],
];

fn arrive(c: &mut Circle, way: [&str; 3], gone: &InboundEvent) {
    for from in way {
        match from {
            "gone" => c.at("bob-tablet").apply(gone),
            from => c.all_from("bob-tablet", from),
        }
    }
}

/// Bob leaves the group on his phone while Ann signs a list that still has him. On his tablet it is
/// gone and stays so, whichever of the three it hears of first.
#[test]
fn a_group_left_on_one_device_does_not_come_back_on_the_other() {
    for way in WAYS {
        let mut c = Circle::of(&["ann", "bob", "dana"], &[]);
        let gone = leave_and_delete(&mut c, "bob");
        c.tell("bob");
        c.change_members("eli", true);
        c.tell("ann");
        arrive(&mut c, way, &gone);
        for device in ["bob", "bob-tablet"] {
            assert!(c.devices[device].group(G).is_none(), "{device}, {way:?}");
        }
        c.settle();
        // Let in again, he has it on both.
        c.change_members("bob", true);
        c.settle();
        assert!(c.is_in("bob") && c.is_in("bob-tablet"), "{way:?}");
    }
}

/// He is let in again before his tablet hears that the phone had deleted the group: it has the
/// group as the phone has.
#[test]
fn a_deletion_from_before_being_let_in_again_does_not_count() {
    for way in WAYS {
        let mut c = Circle::of(&["ann", "bob", "dana"], &[]);
        let gone = leave_and_delete(&mut c, "bob");
        c.tell("bob");
        c.all_from("ann", "bob");
        c.renew();
        c.change_members("bob", true);
        c.tell("ann");
        arrive(&mut c, way, &gone);
        c.settle();
        assert!(c.is_in("bob") && c.is_in("bob-tablet"), "{way:?}");
        let there = c.devices["bob-tablet"].group(G).unwrap().messages.iter();
        let said = there.filter(|m| !m.system).count();
        assert_eq!(said, 0, "what was deleted is gone, {way:?}");
    }
}
