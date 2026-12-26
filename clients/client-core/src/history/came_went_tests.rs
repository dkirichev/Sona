//! What the thread of each device says of whom the admin added and removed.

use super::super::circle_tests::{Circle, G};
use super::super::known_names_tests::listed;
use super::*;

/// The lines about others in the group's thread on `device`.
fn lines(c: &Circle, device: &str) -> Vec<String> {
    let group = c.devices[device].group(G).expect("the group");
    let lines = group.messages.iter().filter(|m| m.system);
    let of_us = ["You were", "You created"];
    let ours = |m: &&StoredMessage| !of_us.iter().any(|w| m.body.starts_with(w));
    lines.filter(ours).map(|m| m.body.clone()).collect()
}

/// Eli is added and removed: a line each at every member, on both devices of those who have two, and
/// the same one there. Who did it reads "You …" on both of theirs.
#[test]
fn every_member_reads_who_was_added_and_removed() {
    let mut c = Circle::of(&["ann", "bob", "dana"], &[]);
    let before = lines(&c, "dana");
    c.change_members("eli", true);
    c.settle();
    c.change_members("eli", false);
    c.settle();
    for device in ["ann", "ann-tablet", "bob", "bob-tablet", "dana"] {
        let said = lines(&c, device);
        let want: &[&str] = match device.starts_with("ann") {
            true => &["You added eli", "You removed eli"],
            false => &["eli was added", "eli was removed"],
        };
        let said: Vec<&str> = said
            .iter()
            .filter(|l| l.contains("eli"))
            .map(|l| &**l)
            .collect();
        assert_eq!(said, want, "{device}");
    }
    assert!(before.is_empty(), "{before:?}");
    // Eli reads of nobody: not of those who were there, nor of himself twice.
    assert!(lines(&c, "eli").is_empty(), "{:?}", lines(&c, "eli"));
    // Bob's phone gets the chats of his tablet: still a line each, whenever each was written.
    let there = c.devices["bob-tablet"].clone();
    let phone = c.at("bob");
    for m in &mut phone.groups.get_mut(G).unwrap().messages {
        m.sent_at += 7200;
    }
    let ours = phone.groups[G].messages.clone();
    let mut joined = ours.clone();
    taking::take_messages(&mut joined, &there.groups[G].messages);
    assert_eq!(joined.len(), ours.len(), "{joined:#?}");
}

/// Bob leaves by himself, and the admin's next list, which lets Eli in, is without him: one line
/// about him, whichever of the two comes first.
#[test]
fn who_left_by_themselves_was_not_removed() {
    for list_first in [false, true] {
        let mut c = Circle::of(&["ann", "bob", "dana"], &[]);
        c.leave("bob");
        c.tell("bob");
        c.all_from("ann", "bob");
        c.change_members("eli", true);
        c.tell("ann");
        let order = match list_first {
            true => ["ann", "bob"],
            false => ["bob", "ann"],
        };
        for to in ["dana", "ann-tablet"] {
            for from in order {
                c.all_from(to, from);
            }
        }
        c.settle();
        for (device, eli) in [
            ("ann", "You added eli"),
            ("ann-tablet", "You added eli"),
            ("dana", "eli was added"),
        ] {
            let said = lines(&c, device);
            assert_eq!(
                said,
                ["bob left the group", eli],
                "{device}, list first: {list_first}"
            );
        }
        // Let in again: that is said, and nothing of before is said twice.
        c.change_members("bob", true);
        c.settle();
        let said = lines(&c, "dana");
        assert_eq!(
            said,
            ["bob left the group", "eli was added", "bob was added"]
        );
    }
}

/// Somebody whom the list has by a new name, or by the key of an account made anew, neither came
/// nor went; and a list that comes a second time says nothing.
#[test]
fn a_new_name_or_key_is_nobody_new() {
    let mut h = History::new();
    h.set_self_primary_key("bob");
    let first = [
        ("ann", "ann"),
        ("bob", "bob"),
        ("dana", "dana"),
        ("eli", "eli"),
    ];
    listed(&mut h, 0, &first);
    let next = [
        ("ann", "ann"),
        ("bob", "bob"),
        ("dana", "dana2"),
        ("elias", "eli"),
        ("finn", "finn"),
    ];
    for _ in 0..2 {
        listed(&mut h, 1, &next);
    }
    let group = h.group(G).unwrap();
    let said: Vec<&str> = group.messages.iter().map(|m| m.body.as_str()).collect();
    assert_eq!(said, ["You were added to the group", "finn was added"]);
}
