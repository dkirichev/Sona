//! What a group's members are shown under (`known_names`): bob's history throughout, as in
//! `claims_tests`.

use super::claims_tests::{bobs, learn, no_roster, own, reopened, roster, text};
use super::*;
use crate::multidevice::{ResolvedDevices, RosterUpdate};

type Found = (ResolvedDevices, RosterUpdate);

fn renamed(device: &str, name: &str) -> InboundEvent {
    InboundEvent::Renamed {
        sender_identity_key: device.into(),
        new_username: name.into(),
    }
}

/// The list numbered `seq` that a group's admin signed.
pub(super) fn list(seq: u64, members: &[(&str, &str)]) -> GroupEpoch {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use ed25519_dalek::{Signer, SigningKey};
    let admin = SigningKey::from_bytes(&[7; 32]);
    let key = STANDARD.encode(admin.verifying_key().as_bytes());
    let entries = members.iter().map(|(name, key)| kt_log::GroupMemberEntry {
        username: (*name).into(),
        identity_key: (*key).into(),
    });
    let mut epoch = GroupEpoch {
        group_id: "g".into(),
        seq,
        members: entries.collect(),
        admin_key: key.clone(),
        admin_identity_key: members[0].1.into(),
        prev_admin_key: (seq > 0).then_some(key),
        timestamp: 1,
        signature: String::new(),
    };
    epoch.signature = STANDARD.encode(admin.sign(&epoch.signing_payload()).to_bytes());
    epoch
}

/// That list arrives.
pub(super) fn listed(h: &mut History, seq: u64, members: &[(&str, &str)]) {
    h.pin_contact("ann", "ann", false);
    h.apply(&InboundEvent::GroupRosterUpdate {
        sender_identity_key: "ann".into(),
        epoch: list(seq, members),
        name: "walks".into(),
        disappearing_secs: None,
        avatar: None,
        beside: None,
    });
    assert_eq!(h.group_admin("g").unwrap().epoch_seq, seq, "refused");
}

fn shown(h: &History) -> Vec<(String, String)> {
    let members = h.group("g").unwrap().members.iter();
    members
        .map(|m| (m.username.clone(), m.identity_key.clone()))
        .collect()
}

fn names(h: &History) -> Vec<String> {
    shown(h).into_iter().map(|(name, _)| name).collect()
}

/// What the shell does with the names that are to be looked up: `log` is what key transparency
/// says of each (`None`: given up).
fn look_up(h: &mut History, log: &[(&str, Option<Found>)]) -> Vec<String> {
    let asked = h.names_to_remember();
    for name in &asked {
        match log.iter().find(|(n, _)| n == name) {
            Some((_, Some(found))) => {
                h.remember_name(name, &found.0);
            }
            Some((_, None)) => h.note_name_given_up(name, None),
            None => {}
        }
    }
    asked
}

fn binding(key: &str) -> Option<Found> {
    Some(no_roster(0, own("0", key)))
}

fn group(h: &mut History) {
    listed(h, 0, &[("ann", "ann"), ("bob", "bob"), ("dana", "dana")]);
}

/// dana is nobody's contact here. She is shown under the name she says she has once key
/// transparency binds it to her key, and not before; also in a list signed later that still has
/// the old one, and after a restart.
#[test]
fn a_member_is_shown_under_the_name_their_key_is_bound_to_now() {
    let mut h = bobs();
    group(&mut h);
    learn(&mut h, "dana", &no_roster(0, own("0", "dana")));
    h.apply(&renamed("dana", "danae"));
    assert_eq!(names(&h), ["ann", "bob", "dana"], "her word alone");
    let asked = look_up(&mut h, &[("danae", binding("dana"))]);
    assert_eq!(asked, ["danae"]);
    assert_eq!(names(&h), ["ann", "bob", "danae"]);
    assert_eq!(h.name_in_group("g", "dana").as_deref(), Some("danae"));

    let mut h = reopened(&h, false);
    assert_eq!(names(&h), ["ann", "bob", "danae"]);
    // The admin has not heard of it.
    listed(
        &mut h,
        1,
        &[
            ("ann", "ann"),
            ("bob", "bob"),
            ("dana", "dana"),
            ("eli", "eli"),
        ],
    );
    assert_eq!(names(&h), ["ann", "bob", "danae", "eli"]);
    assert_eq!(h.names_to_remember(), Vec::<String>::new());
    // The admin has.
    listed(
        &mut h,
        2,
        &[("ann", "ann"), ("bob", "bob"), ("danae", "dana")],
    );
    assert_eq!(names(&h), ["ann", "bob", "danae"]);
    assert!(h.group("g").unwrap().listed_as.is_empty());
}

/// The name a member says is somebody else's; or nothing is known that connects it with them.
#[test]
fn a_name_that_is_not_bound_to_the_members_key_is_not_theirs() {
    let mut h = bobs();
    group(&mut h);
    learn(&mut h, "dana", &no_roster(0, own("0", "dana")));
    h.apply(&renamed("dana", "zoe"));
    look_up(&mut h, &[("zoe", binding("zoe"))]);
    assert_eq!(names(&h), ["ann", "bob", "dana"]);
    // A pair of keys that does not belong together.
    let mut h = bobs();
    group(&mut h);
    learn(&mut h, "dana", &no_roster(0, own("0", "dana")));
    let (mut found, _) = no_roster(0, own("0", "dana"));
    found.devices[0].signing_key = "max/sig".into();
    h.apply(&renamed("dana", "danae"));
    assert!(!h.remember_name("danae", &found));
    assert_eq!(names(&h), ["ann", "bob", "dana"]);
    // Nobody said it, and nothing is known of the key.
    let mut h = bobs();
    group(&mut h);
    assert!(!h.remember_name("danae", &no_roster(0, own("0", "dana")).0));
    assert_eq!(names(&h), ["ann", "bob", "dana"]);
}

/// Two renames in a row, the second heard of first; and back to the first name.
#[test]
fn the_name_of_now_stands_whatever_order_it_is_heard_in() {
    let mut h = bobs();
    group(&mut h);
    learn(&mut h, "dana", &no_roster(0, own("0", "dana")));
    for name in ["danae", "dora"] {
        h.apply(&renamed("dana", name));
    }
    let asked = look_up(&mut h, &[("danae", None), ("dora", binding("dana"))]);
    assert_eq!(asked, ["dora"], "her last word");
    assert_eq!(names(&h), ["ann", "bob", "dora"]);
    // A message she wrote under the first name comes late.
    h.settle_asked.clear();
    h.note_introduction("dana", "dana");
    look_up(&mut h, &[("dana", None)]);
    assert_eq!(names(&h), ["ann", "bob", "dora"]);
    // She takes her first name back.
    h.settle_asked.clear();
    h.apply(&renamed("dana", "dana"));
    assert_eq!(names(&h), ["ann", "bob", "dana"]);
    assert!(h.group("g").unwrap().listed_as.is_empty());
}

/// A list says a name of somebody that is not known here, though their name is: it may be newer,
/// or a mistake.
#[test]
fn a_name_only_the_list_has_is_looked_up() {
    let mut newer = bobs();
    group(&mut newer);
    learn(&mut newer, "dana", &no_roster(0, own("0", "dana")));
    newer.apply(&renamed("dana", "danae"));
    look_up(&mut newer, &[("danae", binding("dana"))]);
    let list = [("ann", "ann"), ("bob", "bob"), ("dora", "dana")];
    listed(&mut newer, 1, &list);
    let mut mistaken = newer.clone();
    assert_eq!(names(&newer), ["ann", "bob", "dora"]);

    let asked = look_up(&mut newer, &[("dora", binding("dana"))]);
    assert_eq!(asked, ["dora"]);
    assert_eq!(newer.present_name("dana"), Some("dora"));
    assert_eq!(names(&newer), ["ann", "bob", "dora"]);

    look_up(&mut mistaken, &[("dora", binding("zoe"))]);
    assert_eq!(names(&mistaken), ["ann", "bob", "danae"]);
}

/// A contact's row was moved to the new name by a version that left the groups as they were.
#[test]
fn a_contact_renamed_earlier_is_shown_so_in_their_groups() {
    let mut h = bobs();
    listed(
        &mut h,
        0,
        &[("ann", "ann"), ("bob", "bob"), ("carol", "carol")],
    );
    let pin = h.contacts.remove("carol").unwrap();
    h.contacts.insert("caz".into(), pin);
    let asked = look_up(&mut h, &[("caz", binding("carol"))]);
    assert_eq!(asked, ["caz"]);
    assert_eq!(names(&h), ["ann", "bob", "caz"]);
}

/// The primary role moved to a linked device, which then changed the name: that device says so
/// itself, and the group's list has neither its key nor its name.
#[test]
fn a_member_who_moved_and_changed_their_name_is_shown_under_it() {
    let mut h = bobs();
    group(&mut h);
    let both = [own("0", "dana"), own("d1", "laptop")];
    learn(&mut h, "dana", &roster(0, 0, &both));
    h.apply(&renamed("laptop", "danae"));
    let asked = look_up(&mut h, &[("danae", binding("laptop"))]);
    assert_eq!(asked, ["danae"]);
    let was = [("ann", "ann"), ("bob", "bob"), ("danae", "dana")];
    assert_eq!(shown(&h), was.map(|(n, k)| (n.to_string(), k.to_string())));
    assert!(h.same_account("dana", "laptop"));
}

/// Whatever a group is told goes to the name of now, also an epoch that still has the old one, and
/// while the names shown are held.
#[test]
fn what_is_sent_goes_to_the_name_of_now() {
    let mut h = bobs();
    group(&mut h);
    learn(&mut h, "dana", &no_roster(0, own("0", "dana")));
    h.apply(&renamed("dana", "danae"));
    look_up(&mut h, &[("danae", binding("dana"))]);
    let names =
        |to: Vec<Listed>| -> Vec<String> { to.into_iter().map(|l| l.member.username).collect() };
    let old = [
        ("ann", "ann"),
        ("bob", "bob"),
        ("dana", "dana"),
        ("eli", "eli"),
    ];
    h.hand_on_epoch(&list(1, &old), 1).unwrap();
    let whom = names(h.group_changes_for("g", false).unwrap());
    assert_eq!(whom, ["ann", "danae", "eli"]);
    h.hold_names(&["g"]);
    h.apply(&renamed("dana", "dora"));
    h.settle_asked.clear();
    look_up(&mut h, &[("dora", binding("dana"))]);
    assert_eq!(h.group("g").unwrap().members[2].username, "danae");
    assert_eq!(names(h.members_listed("g")), ["ann", "dora", "eli"]);
}

/// While a call of the group runs its members keep the names they had when it began, whatever
/// list comes.
#[test]
fn names_stay_while_they_are_held() {
    let mut h = bobs();
    group(&mut h);
    learn(&mut h, "dana", &no_roster(0, own("0", "dana")));
    assert!(!h.hold_names(&["g"]));
    h.apply(&renamed("dana", "danae"));
    look_up(&mut h, &[("danae", binding("dana"))]);
    assert_eq!(names(&h), ["ann", "bob", "dana"]);
    listed(
        &mut h,
        1,
        &[
            ("ann", "ann"),
            ("bob", "bob"),
            ("danae", "dana"),
            ("eli", "eli"),
        ],
    );
    assert_eq!(names(&h), ["ann", "bob", "dana", "eli"]);
    assert!(!h.hold_names(&["g"]));
    assert!(h.hold_names(&[]));
    assert_eq!(names(&h), ["ann", "bob", "danae", "eli"]);
    assert!(h.group("g").unwrap().listed_as.is_empty());
}

/// A new list has another key for the same member. What they sent is theirs once it is known that
/// they handed the one on to the other; until then it only bears their name.
#[test]
fn what_a_member_sent_stays_theirs_when_the_list_has_their_new_key() {
    let mut h = bobs();
    group(&mut h);
    learn(&mut h, "dana", &no_roster(0, own("0", "dana")));
    h.record_group_message("g", "dana", "m1", "from the phone", 1, None, None);
    h.react_group("g", "m1", "dana", "+", true);
    let list = [("ann", "ann"), ("bob", "bob"), ("dana", "laptop")];
    let mut told = h.clone();
    listed(&mut h, 1, &list);
    let sent = |h: &History| h.group_message("g", "m1").unwrap().clone();
    let sender = |h: &History| sent(h).sender;
    assert_eq!(sender(&h).as_deref(), Some("dana"));
    assert_eq!(h.name_in_group("g", "dana").as_deref(), Some("dana"));
    let question = h.replaced_members("bob");
    assert_eq!(question.len(), 1);
    assert_eq!((&*question[0].from, &*question[0].to), ("dana", "laptop"));
    assert_eq!(question[0].signer.as_deref(), Some("dana/sig"));

    let mut h = reopened(&h, false);
    let mut nobody_knows = h.clone();
    h.note_handed_on("dana", "laptop");
    assert_eq!(sender(&h).as_deref(), Some("laptop"));
    assert_eq!(sent(&h).reactions[0].reactor, "laptop");
    assert!(h.replaced_members("bob").is_empty() && h.group("g").unwrap().replaced.is_empty());

    nobody_knows.note_replacement_unproven(&question[0]);
    assert!(nobody_knows.replaced_members("bob").is_empty());
    assert_eq!(sender(&nobody_knows).as_deref(), Some("dana"));
    // Known before the list came: at once.
    told.note_handed_on("dana", "laptop");
    listed(&mut told, 1, &list);
    assert_eq!(sender(&told).as_deref(), Some("laptop"));
}

/// A list has somebody else in the place of a member, and that one changes their name then: what
/// the first one wrote goes on under the name they had.
#[test]
fn whoever_takes_a_members_place_does_not_give_them_their_name() {
    let mut h = bobs();
    group(&mut h);
    listed(
        &mut h,
        1,
        &[("ann", "ann"), ("bob", "bob"), ("dana", "other")],
    );
    let question = h.replaced_members("bob").remove(0);
    h.note_replacement_unproven(&question);
    learn(&mut h, "dana", &no_roster(1, own("0", "other")));
    h.note_introduction("other", "zoe");
    assert_eq!(look_up(&mut h, &[("zoe", binding("other"))]), ["zoe"]);
    assert_eq!(names(&h), ["ann", "bob", "zoe"]);
    assert_eq!(h.name_in_group("g", "other").as_deref(), Some("zoe"));
    assert_eq!(h.name_in_group("g", "dana").as_deref(), Some("dana"));
}

/// A name is a member's as long as it leads to them: once somebody else has it, it speaks for
/// them no more, though they had it.
#[test]
fn a_name_somebody_else_has_by_now_is_not_the_members() {
    let mut h = bobs();
    group(&mut h);
    learn(&mut h, "dana", &no_roster(0, own("0", "dana")));
    h.note_introduction("dana", "danae");
    look_up(&mut h, &[("danae", binding("dana"))]);
    learn(&mut h, "danae", &no_roster(0, own("0", "dana")));
    assert!(h.goes_by_name("dana", "dana") && h.goes_by_name("dana", "danae"));
    assert!(!h.goes_by_name("dana", "carol"));
    learn(&mut h, "dana", &no_roster(1, own("0", "zoe")));
    assert!(!h.goes_by_name("dana", "dana") && h.goes_by_name("dana", "danae"));
    // With linked devices the name leads to those it lists.
    let hers = [own("0", "dana"), own("d1", "laptop")];
    learn(&mut h, "danae", &roster(0, 0, &hers));
    assert!(h.goes_by_name("laptop", "danae") && h.goes_by_name("dana", "danae"));
    learn(&mut h, "danae", &roster(0, 1, &hers[..1]));
    assert!(!h.goes_by_name("laptop", "danae") && h.goes_by_name("dana", "danae"));
}

/// The only name kept for somebody who is in two groups is given up.
#[test]
fn a_name_given_up_by_a_member_of_two_groups() {
    let mut h = bobs();
    group(&mut h);
    let second = h.groups["g"].clone();
    h.groups.insert("g2".into(), second);
    h.note_present_name("dana", "laptop", "dana");
    assert_eq!(h.known_names["dana"], ["dana"]);
    h.note_name_given_up("dana", None);
    assert!(!h.known_names.contains_key("dana"));
    assert_eq!(names(&h), ["ann", "bob", "dana"]);
}

/// We changed our own name: every group shows us under it, by our key. And a member listed under
/// a name that is ours by now is not us.
#[test]
fn our_own_name_and_a_member_who_had_it_before() {
    let mut h = bobs();
    group(&mut h);
    h.note_own_name("bobby");
    assert_eq!(names(&h), ["ann", "bobby", "dana"]);
    let member = |h: &History, at: usize| h.group("g").unwrap().members[at].clone();
    assert!(h.is_me(&member(&h, 1), "bobby"));
    // We take the name dana gave up.
    h.apply(&text("dana", "danae", "hello"));
    h.note_introduction("dana", "danae");
    h.note_own_name("dana");
    assert!(h.is_me(&member(&h, 1), "dana"));
    assert!(!h.is_me(&member(&h, 2), "dana"));
    // Who called us "bob" or "bobby" meant us; "dana" is us by now, whoever it was.
    assert_eq!(h.former_names_in("g", true), ["bob", "bobby"]);
}

/// Our primary role moved. The list with our new key neither takes us out nor lets us in, on a
/// device that knows of the move and on one that does not yet; one that has none of our keys does.
#[test]
fn a_list_with_our_new_key_neither_removes_nor_adds_us() {
    let before = [own("0", "bob"), own("t", "tablet"), own("l", "laptop")];
    let after = roster(
        1,
        1,
        &[own("0", "tablet"), own("b", "bob"), own("l", "laptop")],
    );
    for knows in [false, true] {
        let mut h = bobs();
        h.set_self_device("l", false);
        group(&mut h);
        learn(&mut h, "bob", &roster(0, 0, &before));
        if knows {
            learn(&mut h, "bob", &after);
            h.adopt_self(&after.0);
            assert!(h.is_ours("bob"));
        }
        let lines = |h: &History| -> Vec<String> {
            let messages = h.group("g").unwrap().messages.iter();
            messages.map(|m| m.body.clone()).collect()
        };
        listed(
            &mut h,
            1,
            &[("ann", "ann"), ("bob", "tablet"), ("dana", "dana")],
        );
        assert!(!h.group("g").unwrap().left);
        assert_eq!(lines(&h), [known_names::ADDED], "knows: {knows}");
        listed(&mut h, 2, &[("ann", "ann"), ("dana", "dana")]);
        assert!(h.group("g").unwrap().left);
        assert_eq!(lines(&h), [known_names::ADDED, known_names::REMOVED]);
        listed(
            &mut h,
            3,
            &[("ann", "ann"), ("dana", "dana"), ("bob", "tablet")],
        );
        assert!(!h.group("g").unwrap().left);
    }
}

/// We moved to another device before anything here kept that, and the earlier one is unlinked: a
/// group has our name with a key nobody is known by. Once the relay has said that it was ours, we
/// are the member it lists.
#[test]
fn a_list_with_a_key_we_had_long_ago_has_us() {
    let mut h = bobs();
    listed(
        &mut h,
        0,
        &[("ann", "ann"), ("bob", "phone"), ("dana", "dana")],
    );
    let us = |h: &History| {
        let g = h.group("g").unwrap();
        h.member_speaking(g, "bob").map(|m| m.identity_key.clone())
    };
    assert_eq!(us(&h), None);
    let question = h.replaced_members("bob");
    assert_eq!(question.len(), 1);
    assert_eq!((&*question[0].from, &*question[0].to), ("phone", "bob"));
    let mut nobody_knows = h.clone();
    nobody_knows.note_replacement_unproven(&question[0]);
    assert!(nobody_knows.replaced_members("bob").is_empty());
    h.note_handed_on("phone", "bob");
    assert!(h.replaced_members("bob").is_empty());
    assert_eq!(us(&h).as_deref(), Some("phone"));
}

/// Taken for removed by a list that had our new key before this device knew it for ours: once it
/// does, we are in the group again. Whoever left stays out.
#[test]
fn a_group_that_lists_us_is_not_one_we_were_removed_from() {
    let moved = roster(1, 1, &[own("0", "tablet"), own("l", "bob")]);
    for (word, back) in [(known_names::REMOVED, true), (known_names::LEFT, false)] {
        let mut h = bobs();
        listed(&mut h, 0, &[("ann", "ann"), ("bob", "tablet")]);
        h.set_group_left("g", true);
        h.record_group_system("g", word, 1);
        let mut h = reopened(&h, false);
        assert!(h.group("g").unwrap().left);
        h.set_self_device("l", false);
        learn(&mut h, "bob", &moved);
        h.adopt_self(&moved.0);
        assert_eq!(!h.group("g").unwrap().left, back, "{word}");
    }
}
