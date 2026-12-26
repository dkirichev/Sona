//! A device that has its chats already and is given them again (`history::taking`): it was away for
//! longer than the relay keeps what waits for it, or its user asked for everything.

use super::handover::*;
use super::*;

const NOW: u64 = 1_700_000_000;
const DAY: u64 = 86_400;
const BOB: &str = "bobkey";

fn key() -> String {
    crypto_core::sync::link_secret_b64(&[7; 32])
}

/// The primary, with Bob for a contact, and a device it has just linked.
fn ours() -> (History, History) {
    let device = |id: &str, key: &str| RosterDevice {
        device_id: id.into(),
        identity_key: key.into(),
        signing_key: format!("{key}-signs"),
    };
    let [mut a, b] = [("0", "me"), ("1", "linked")].map(|(id, key)| {
        let mut h = History::new();
        h.set_self_device(id, id == "0");
        h.set_self_primary_key("me");
        h.know_this_device(key, &format!("{key}-signs"));
        let devices = vec![device("0", "me"), device("1", "linked")];
        h.pin_roster("me-name", 0, 0, "me", devices).unwrap();
        h
    });
    a.pin_contact("bob", BOB, false);
    (a, b)
}

/// All that is due is given and taken.
fn give(a: &mut History, b: &mut History) {
    while let Some(mut run) = a.begin_handover(NOW * 2) {
        take(&mut run, b);
        a.handover_out(&run);
    }
}

fn take(run: &mut Run, b: &mut History) {
    while let Some(part) = run.next_part(&|_| None) {
        let part = serde_json::from_slice(&serde_json::to_vec(&part).unwrap()).unwrap();
        assert!(b.take_part(part, NOW));
    }
}

/// `b` is linked and has everything there is.
fn link(a: &mut History, b: &mut History) {
    a.hand_over_to("linked", key(), vec![], 1);
    b.begin_taking(Taking::new(key(), NOW));
    give(a, b);
    a.heard_from_linked("linked", 1);
    give(a, b);
    assert!(!b.taking().unwrap().waits());
}

/// `b` asks for what is new since then, or for everything.
fn ask(a: &mut History, b: &mut History, since: Option<u64>) {
    assert!(a.handover_asked("linked", |_| true, &key(), since, 1_000));
    let asked = Asked {
        provisioning_id: "p".into(),
        link_secret_b64: key(),
        there: false,
    };
    b.begin_taking(Taking::asked_for(key(), asked, since.is_none(), NOW));
}

fn write(h: &mut History, id: &str, at: u64) {
    h.record(BOB, Direction::Incoming, id, &"words ".repeat(40), at);
}

fn write_some(h: &mut History, id: &str, n: u64, at: u64) {
    (0..n).for_each(|i| write(h, &format!("{id}{i}"), at + i));
}

fn alike(a: &History, b: &History) {
    let ids = |h: &History| -> Vec<String> {
        let all = h.messages(BOB).iter();
        all.map(|m| m.msg_id.clone()).collect()
    };
    let (there, here) = (ids(a), ids(b));
    let other = (0..there.len()).find(|n| here.get(*n) != there.get(*n));
    assert!(there == here, "not alike from {other:?} on");
}

/// Weeks without this device, and more was written in a chat than comes with the last messages of
/// each: all of it is below what is here, and what came to both since stays the last.
#[test]
fn what_was_missed_goes_behind_what_was_there() {
    let (mut a, mut b) = ours();
    write_some(&mut a, "old", 50, NOW - 100 * DAY);
    link(&mut a, &mut b);
    alike(&a, &b);
    write_some(&mut a, "missed", 60, NOW - 10 * DAY);
    ask(&mut a, &mut b, Some(NOW - 40 * DAY));
    let mut run = a.begin_handover(NOW).unwrap();
    for h in [&mut a, &mut b] {
        write(h, "just now", NOW);
    }
    take(&mut run, &mut b);
    alike(&a, &b);
}

/// The same with everything asked for, in many parts, the newest first.
#[test]
fn everything_again_finds_its_place_around_what_was_there() {
    let (mut a, mut b) = ours();
    write_some(&mut a, "old", 50, NOW - 100 * DAY);
    link(&mut a, &mut b);
    write_some(&mut a, "missed", 9000, NOW - 10 * DAY);
    ask(&mut a, &mut b, None);
    let mut run = a.begin_handover(NOW).unwrap();
    for h in [&mut a, &mut b] {
        write(h, "just now", NOW);
    }
    take(&mut run, &mut b);
    alike(&a, &b);
}

/// One message whose sender did not know the new device yet, and many after it from who did.
#[test]
fn one_missed_while_linking_goes_before_the_next_that_came() {
    let (mut a, mut b) = ours();
    write_some(&mut a, "old", 50, NOW - 100 * DAY);
    a.hand_over_to("linked", key(), vec![], 1);
    b.begin_taking(Taking::new(key(), NOW));
    let mut run = a.begin_handover(NOW).unwrap();
    take(&mut run, &mut b);
    a.handover_out(&run);
    write(&mut a, "missed", NOW + 2);
    for h in [&mut a, &mut b] {
        write_some(h, "both", 60, NOW + 10);
    }
    a.heard_from_linked("linked", NOW + 100);
    give(&mut a, &mut b);
    alike(&a, &b);
}

fn group(list: u64) -> GroupRecord {
    GroupRecord {
        name: "team".into(),
        members: vec![GroupMember {
            username: "me-name".into(),
            identity_key: "me".into(),
        }],
        admin: Some(GroupAdmin {
            epoch_seq: list,
            admin_key: "k".into(),
            admin_identity_key: "me".into(),
            creator_admin_key: None,
        }),
        ..Default::default()
    }
}

fn picture(of: &str) -> Option<String> {
    Some(format!(
        "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB{}",
        of.repeat(400)
    ))
}

/// The members of a group changed while this device was away: that is taken over, and what its user
/// has set for the group here since then stays.
#[test]
fn a_group_whose_members_changed_stays_as_its_user_set_it_here() {
    let (mut a, mut b) = ours();
    a.groups.insert("g".into(), group(1));
    link(&mut a, &mut b);
    a.groups.get_mut("g").unwrap().admin = group(3).admin;
    a.set_for_group("g", |g| g.archived = true);
    b.set_for_group("g", |g| (g.pinned, g.muted_until) = (true, Some(NOW * 2)));
    ask(&mut a, &mut b, Some(NOW - 40 * DAY));
    give(&mut a, &mut b);
    let g = &b.groups["g"];
    assert_eq!(g.admin, group(3).admin);
    assert_eq!((g.pinned, g.muted_until), (true, Some(NOW * 2)));
    assert!(g.archived, "and what was set there is taken over");
}

/// Our own picture was changed, then removed, while this device was away.
#[test]
fn our_picture_is_the_later_one_after_a_long_absence() {
    let (mut a, mut b) = ours();
    a.set_my_avatar(picture("A"));
    a.picture_set_here();
    link(&mut a, &mut b);
    for now in [picture("B"), None] {
        a.set_my_avatar(now);
        a.picture_set_here();
        ask(&mut a, &mut b, Some(NOW - 40 * DAY));
        give(&mut a, &mut b);
        assert_eq!(b.my_avatar(), a.my_avatar());
    }
    // One that was set here since is later.
    b.set_my_avatar(picture("C"));
    b.picture_set_here();
    ask(&mut a, &mut b, None);
    give(&mut a, &mut b);
    assert_eq!(b.my_avatar(), picture("C").as_deref());
}

/// A chat is deleted here while it is on its way, and then an earlier deletion of it is heard of.
#[test]
fn of_two_deletions_on_the_way_the_later_counts() {
    let (mut a, mut b) = ours();
    write_some(&mut a, "old", 9000, NOW - 9100);
    a.hand_over_to("linked", key(), vec![], 1);
    b.begin_taking(Taking::new(key(), NOW));
    let mut run = a.begin_handover(NOW).unwrap();
    b.take_part(run.next_part(&|_| None).unwrap(), NOW);
    b.delete_conversation(BOB);
    b.drop_from_taking_until(BOB, NOW - 9000);
    take(&mut run, &mut b);
    assert_eq!(b.messages(BOB).len(), 0);
}

/// A contact goes by another name since, which this device did not hear of: one contact, by the
/// name they have now, with what is set for them here.
#[test]
fn a_contact_renamed_meanwhile_is_there_once() {
    let (mut a, mut b) = ours();
    link(&mut a, &mut b);
    b.set_for_contact("bob", |p| p.pinned = true);
    assert!(a.rename_contact(BOB, "robert"));
    ask(&mut a, &mut b, None);
    give(&mut a, &mut b);
    assert_eq!(b.contacts.keys().collect::<Vec<_>>(), ["robert"]);
    assert!(b.contacts["robert"].pinned);
}

/// A group was left, or only deleted, on another device while this one was away.
#[test]
fn a_group_deleted_meanwhile_is_deleted_here() {
    for left in [true, false] {
        let (mut a, mut b) = ours();
        a.groups.insert("g".into(), group(2));
        link(&mut a, &mut b);
        if left {
            a.tell_group("g", GroupNews::Left, NOW);
        }
        a.delete_group_here("g");
        ask(&mut a, &mut b, Some(NOW - 40 * DAY));
        give(&mut a, &mut b);
        assert!(!b.groups.contains_key("g"), "left {left}");
    }
}

/// They took it while the chats were on their way here, and this device heard of that before the
/// chats came, which still have the name of before: it does not come back.
#[test]
fn a_contact_renamed_while_the_chats_were_on_their_way_keeps_the_new_name() {
    let (mut a, mut b) = ours();
    link(&mut a, &mut b);
    ask(&mut a, &mut b, None);
    let mut run = a.begin_handover(NOW).unwrap();
    let goes_by = |h: &mut History, name: &str| assert!(h.take_name(BOB, BOB, name));
    goes_by(&mut b, "robert");
    take(&mut run, &mut b);
    assert_eq!(b.contacts.keys().collect::<Vec<_>>(), ["robert"]);
    // Back to it since, and that this device did not hear of.
    for name in ["robert", "bob"] {
        goes_by(&mut a, name);
    }
    ask(&mut a, &mut b, None);
    give(&mut a, &mut b);
    assert_eq!(b.contacts.keys().collect::<Vec<_>>(), ["bob"]);
}
