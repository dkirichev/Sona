use std::sync::Arc;

use super::handover::*;
use super::*;
use crate::AttachmentRef;

const NOW: u64 = 1_700_000_000;

fn primary(chats: usize, each: usize) -> History {
    let mut h = History::new();
    h.set_self_device("0", true);
    h.set_self_primary_key("me");
    for c in 0..chats {
        let peer = format!("peer{c}");
        h.pin_contact(&format!("name{c}"), &peer, c == 0);
        for i in 0..each {
            let way = if i % 2 == 0 {
                Direction::Incoming
            } else {
                Direction::Outgoing
            };
            let at = NOW - 1_000_000 + (i * 10 + c) as u64;
            h.record(&peer, way, &format!("{c}-{i}"), &format!("text {i}"), at);
        }
    }
    h
}

/// The device `linked`, listed as ours, gets everything.
fn hand(h: &mut History) {
    let device = |id: &str, key: &str| RosterDevice {
        device_id: id.into(),
        identity_key: key.into(),
        signing_key: format!("{key}-signs"),
    };
    let devices = vec![device("0", "me"), device("1", "linked")];
    h.pin_roster("me-name", 0, 0, "me", devices).unwrap();
    h.hand_over_to(
        "linked",
        crypto_core::sync::link_secret_b64(&[7; 32]),
        vec![],
        1,
    );
}

fn linked(from: &History) -> History {
    let mut h = History::new();
    h.set_self_device("1", false);
    h.set_self_primary_key("me");
    h.begin_taking(Taking::new(from.handing[0].key.clone(), NOW));
    h
}

/// As it is on the relay and back.
fn sent(part: Part) -> Part {
    serde_json::from_slice(&serde_json::to_vec(&part).unwrap()).unwrap()
}

fn all_parts(run: &mut Run) -> Vec<Part> {
    std::iter::from_fn(|| run.next_part(&|_| None))
        .map(sent)
        .collect()
}

fn ids(h: &History, peer: &str) -> Vec<String> {
    let all = h.messages(peer).iter();
    all.map(|m| m.msg_id.clone()).collect()
}

#[test]
fn the_last_messages_of_every_chat_are_in_the_first_part_and_all_come_in_order() {
    let mut a = primary(5, 9000);
    hand(&mut a);
    let mut run = a.begin_handover(NOW).unwrap();
    let parts = all_parts(&mut run);
    assert!(parts.len() > 2, "{} parts", parts.len());
    let mut b = linked(&a);
    for (i, part) in parts.into_iter().enumerate() {
        assert!(b.take_part(part, NOW));
        if i == 0 {
            for c in 0..5 {
                let there = ids(&b, &format!("peer{c}"));
                assert_eq!(there.last().unwrap(), &format!("{c}-8999"));
                assert_eq!(there.len(), 40);
            }
            assert_eq!(b.contacts().len(), 5);
            assert!(b.contact_verified("name0"));
            let t = b.taking().unwrap();
            assert_eq!((t.got, t.total), (200, 45_000));
            assert!(t.whole_waits());
        }
    }
    for c in 0..5 {
        let peer = format!("peer{c}");
        assert_eq!(ids(&a, &peer), ids(&b, &peer));
    }
    let t = b.taking().unwrap();
    assert_eq!((t.got, t.whole_waits(), t.waits()), (45_000, false, true));
}

#[test]
fn a_history_no_single_piece_could_hold_goes_in_parts_of_a_few_megabytes() {
    let mut a = History::new();
    a.set_self_device("0", true);
    a.set_self_primary_key("me");
    a.pin_contact("name", "peer", false);
    let long = "x".repeat(16_000);
    for i in 0..2500 {
        let at = NOW - 100_000 + i;
        a.record("peer", Direction::Incoming, &format!("{i}"), &long, at);
    }
    hand(&mut a);
    assert!(a.export_plaintext().len() > 32 * 1024 * 1024);
    let mut run = a.begin_handover(NOW).unwrap();
    let mut b = linked(&a);
    let mut n = 0;
    while let Some(part) = run.next_part(&|_| None) {
        let sealed = serde_json::to_vec(&part).unwrap();
        assert!(sealed.len() < 5 * 1024 * 1024, "{} bytes", sealed.len());
        assert!(b.take_part(sent(part), NOW));
        n += 1;
    }
    assert!((8..20).contains(&n), "{n} parts");
    assert_eq!(ids(&a, "peer"), ids(&b, "peer"));
    // In one piece, for a device that takes no parts: the last of it.
    let some = a.export_within(4 * 1024 * 1024);
    assert!(some.len() <= 4 * 1024 * 1024);
    let there = ids(&History::import_plaintext(&some).unwrap(), "peer");
    assert!(there.len() > 200);
    assert_eq!(there, ids(&a, "peer")[2500 - there.len()..]);
}

#[test]
fn a_run_that_was_cut_off_is_followed_by_another_and_nothing_is_there_twice() {
    let mut a = primary(2, 30_000);
    hand(&mut a);
    let mut cut = a.begin_handover(NOW).unwrap();
    let mut b = linked(&a);
    b.take_part(sent(cut.next_part(&|_| None).unwrap()), NOW);
    b.take_part(sent(cut.next_part(&|_| None).unwrap()), NOW);
    // Closed, and opened again.
    let mut a: History = serde_json::from_slice(&serde_json::to_vec(&a).unwrap()).unwrap();
    assert_eq!(a.handover_due(), Some(0));
    let mut run = a.begin_handover(NOW + 5).unwrap();
    let looks = b.taking().unwrap().where_to_look(0);
    assert_eq!(looks, [(0, 2), (1, 0)]);
    for part in all_parts(&mut run) {
        assert!(b.take_part(part, NOW));
    }
    for peer in ["peer0", "peer1"] {
        assert_eq!(ids(&a, peer), ids(&b, peer));
    }
    a.handover_out(&run);
    assert_eq!(a.handover_due(), None);
    // A part of the run that was left does not count any more.
    assert!(!b.take_part(sent(cut.next_part(&|_| None).unwrap()), NOW));
}

#[test]
fn what_only_the_primary_was_told_during_the_linking_is_made_up_for() {
    let mut a = primary(2, 100);
    hand(&mut a);
    let mut run = a.begin_handover(NOW).unwrap();
    let mut b = linked(&a);
    for part in all_parts(&mut run) {
        b.take_part(part, NOW);
    }
    a.handover_out(&run);
    // Meanwhile, at the primary: a message whose sender did not know the new device yet, the
    // chat read, a tick, an edit, a reaction, a pin.
    a.record(
        "peer0",
        Direction::Incoming,
        "late",
        "are you there?",
        NOW + 3,
    );
    a.mark_seen_receipted("peer0", &a.incoming_ids("peer0"));
    a.mark_receipt("peer1", &["1-99".into()], true);
    a.react("peer1", "1-98", "peer1", "🎉", true);
    a.set_msg_pinned("peer1", "1-97", true);
    // At the new device, a message that came to both.
    a.record("peer0", Direction::Incoming, "both", "hello?", NOW + 4);
    b.record("peer0", Direction::Incoming, "both", "hello?", NOW + 4);
    assert_eq!(b.unread_count("peer0"), 51);

    assert!(a.heard_from_linked("linked", NOW + 10));
    assert!(!a.heard_from_linked("linked", NOW + 11), "once");
    assert!(a.begin_handover(NOW + 69).is_none(), "not at once");
    let mut news = a.begin_handover(NOW + 70).unwrap();
    for part in all_parts(&mut news) {
        assert!(b.take_part(part, NOW));
    }
    a.handover_out(&news);
    assert_eq!(a.handover_due(), None);
    assert_eq!(ids(&a, "peer0"), ids(&b, "peer0"));
    assert_eq!(
        b.unread_count("peer0"),
        1,
        "only what came after it was read"
    );
    let there = |id: &str| b.message("peer1", id).unwrap().clone();
    assert_eq!(there("1-99").status, DeliveryStatus::Seen);
    assert_eq!(there("1-98").reactions.len(), 1);
    assert!(there("1-97").pinned);
    assert!(!b.taking().unwrap().waits());
}

#[test]
fn what_is_deleted_on_the_new_device_while_the_rest_is_on_its_way_stays_deleted() {
    let mut a = primary(3, 9000);
    hand(&mut a);
    let mut run = a.begin_handover(NOW).unwrap();
    let mut b = linked(&a);
    b.take_part(sent(run.next_part(&|_| None).unwrap()), NOW);
    b.delete_conversation("peer1");
    b.remove_contact("name1");
    while let Some(part) = run.next_part(&|_| None) {
        b.take_part(sent(part), NOW);
    }
    assert!(ids(&b, "peer1").is_empty());
    assert_eq!(ids(&b, "peer0").len(), 9000);
}

/// The short run at the end brings the last messages once more, and by then some of them may be
/// deleted on the new device: one's own only here, a group's by anybody for everyone.
#[test]
fn a_message_deleted_on_the_new_device_does_not_come_back_with_the_short_run() {
    let mut a = primary(1, 10);
    let group = GroupRecord {
        name: "team".into(),
        ..GroupRecord::default()
    };
    a.groups.insert("g".into(), group);
    for (id, sender) in [("g1", "peer0"), ("g2", "peer0"), ("g3", "me")] {
        a.record_group_message("g", sender, id, "words", NOW - 50, None, None);
    }
    hand(&mut a);
    let mut run = a.begin_handover(NOW).unwrap();
    let mut b = linked(&a);
    while let Some(part) = run.next_part(&|_| None) {
        b.take_part(sent(part), NOW);
    }
    a.handover_out(&run);
    assert_eq!(b.groups["g"].messages.len(), 3);
    b.delete_message("peer0", "0-9");
    b.apply_incoming_group_delete("g", "g1", "peer0");
    b.apply_incoming_group_delete("g", "g2", "somebody else");
    b.delete_group_message("g", "g3");
    a.heard_from_linked("linked", NOW);
    let mut news = a.begin_handover(NOW + 60).unwrap();
    while let Some(part) = news.next_part(&|_| None) {
        assert!(b.take_part(sent(part), NOW + 60));
    }
    assert!(!b.taking().unwrap().waits());
    assert_eq!(ids(&b, "peer0").len(), 9);
    let there = b.groups["g"].messages.iter().map(|m| m.msg_id.as_str());
    assert_eq!(there.collect::<Vec<_>>(), ["g2"]);
}

#[test]
fn a_line_both_devices_wrote_about_one_event_is_there_once() {
    let mut a = primary(1, 10);
    hand(&mut a);
    let mut run = a.begin_handover(NOW).unwrap();
    let mut b = linked(&a);
    while let Some(part) = run.next_part(&|_| None) {
        b.take_part(sent(part), NOW);
    }
    a.handover_out(&run);
    a.record_system("peer0", "Disappearing messages: 1 day", NOW + 1);
    a.record_call_event("peer0", "Missed call", NOW + 10);
    a.record_call_event("peer0", "Missed call", NOW + 20);
    // The new device was told of the timer too, and of one of the calls.
    b.record_system("peer0", "Disappearing messages: 1 day", NOW + 4);
    b.record_call_event("peer0", "Missed call", NOW + 12);
    a.heard_from_linked("linked", NOW);
    let mut news = a.begin_handover(NOW + 60).unwrap();
    while let Some(part) = news.next_part(&|_| None) {
        assert!(b.take_part(sent(part), NOW + 60));
    }
    let lines = |h: &History| {
        let lines = h.messages("peer0").iter().filter(|m| m.system);
        lines.map(|m| m.body.clone()).collect::<Vec<_>>()
    };
    assert_eq!(lines(&a).len(), 3);
    assert_eq!(lines(&b), lines(&a));
}

#[test]
fn what_is_the_accounts_own_goes_along_and_what_is_the_devices_does_not() {
    let mut a = primary(1, 3);
    let face = format!(
        "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB{}",
        "A".repeat(400)
    );
    a.set_my_avatar(Some(face.clone()));
    a.set_contact_avatar("peer0", Some(face.clone()));
    a.set_request_prefs(true, true);
    a.note_own_rename("before", "me-name");
    hand(&mut a);
    let mut run = a.begin_handover(NOW).unwrap();
    let part = sent(run.next_part(&|_| None).unwrap());
    let mut b = linked(&a);
    b.take_own(part.base().unwrap());
    b.take_part(part, NOW);
    assert_eq!(b.my_avatar(), Some(face.as_str()));
    assert_eq!(b.avatar_for_peer("peer0"), Some(face));
    assert_eq!(b.request_prefs(), (true, true));
    assert_eq!(b.previous_usernames(), ["before"]);
    assert!(b.handing.is_empty() && b.pinned_roster("me-name").is_none());
    let one_piece = History::import_plaintext(&a.export_plaintext()).unwrap();
    assert!(one_piece.handing.is_empty() && one_piece.taking.is_none());
}

#[test]
fn a_device_that_is_no_longer_ours_gets_nothing() {
    let mut a = primary(1, 3);
    hand(&mut a);
    let run = a.begin_handover(NOW).unwrap();
    assert!(a.handover_wanted(&run));
    let only_us = vec![RosterDevice {
        device_id: "0".into(),
        identity_key: "me".into(),
        signing_key: "me-signs".into(),
    }];
    a.pin_roster("me-name", 0, 1, "me", only_us).unwrap();
    assert!(!a.handover_wanted(&run));
    a.hand_only_to_ours();
    assert_eq!(a.handover_due(), None);
    assert!(!a.grant_handover("linked", "k", "", None));
}

#[test]
fn a_history_of_an_older_version_opens_and_has_nothing_to_hand_over() {
    let mut old: serde_json::Value = serde_json::to_value(primary(1, 2)).unwrap();
    assert!(old.get("handing").is_none() && old.get("taking").is_none());
    old["conversations"]["peer0"]["messages"][0]["body"] = "kept".into();
    let h: History = serde_json::from_value(old).unwrap();
    assert_eq!(h.messages("peer0")[0].body, "kept");
    assert!(h.taking().is_none() && h.handover_due().is_none());
}

#[test]
fn pictures_that_would_fill_the_first_part_come_after_it() {
    let mut a = primary(60, 2);
    for c in 0..60 {
        let face = format!(
            "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB{}",
            "A".repeat(100_000)
        );
        assert!(a.set_contact_avatar(&format!("peer{c}"), Some(face)));
    }
    let file = AttachmentRef {
        blob_id: "b".into(),
        key: "k".into(),
        filename: "a.jpg".into(),
        size: 1,
        content_hash: "h".into(),
        ts: NOW,
        voice: false,
        duration_secs: 0,
        caption: None,
        peaks: vec![],
        px: None,
        reply: None,
    };
    a.record_attachment("peer0", Direction::Incoming, "file", file, NOW, None);
    hand(&mut a);
    let mut run = a.begin_handover(NOW).unwrap();
    let mut b = linked(&a);
    let first = sent(run.next_part(&|_| None).unwrap());
    assert!(serde_json::to_vec(&first).unwrap().len() < 1_300_000);
    b.take_part(first, NOW);
    assert_eq!(b.messages("peer59").len(), 2);
    assert!(b.message("peer0", "file").unwrap().attachment.is_some());
    while let Some(part) = run.next_part(&|_| None) {
        b.take_part(sent(part), NOW);
    }
    assert!((0..60).all(|c| b.avatar_for_peer(&format!("peer{c}")).is_some()));
}

/// What a group is called, and its picture, are the later ones on both devices, whichever of them
/// heard of a change while the other was being linked. Pictures go apart from the rest, and the
/// short run has only the new ones: the others are not taken for removed.
#[test]
fn a_groups_name_and_picture_are_the_later_ones_after_linking() {
    let png = |c: &str| {
        format!(
            "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB{}",
            c.repeat(400)
        )
    };
    let mut a = primary(1, 3);
    a.know_this_device("me", "me-signs");
    let group = |name: &str| GroupRecord {
        name: name.into(),
        members: vec![GroupMember {
            username: "me-name".into(),
            identity_key: "me".into(),
        }],
        ..GroupRecord::default()
    };
    let all = ["kept", "given", "taken", "there", "named"];
    for id in all {
        a.groups.insert(id.into(), group("before"));
        a.set_group_avatar(id, Some(png("A")));
        a.tell_group(id, GroupNews::Picture, NOW);
        // (Long before the linking.)
        let set = a.groups.get_mut(id).unwrap().set.picture.as_mut();
        set.unwrap().at = (NOW - 1_000_000) * 1000;
    }
    a.groups.get_mut("given").unwrap().avatar = None;
    hand(&mut a);
    let mut run = a.begin_handover(NOW).unwrap();
    let mut b = linked(&a);
    b.know_this_device("linked", "linked-signs");
    while let Some(part) = run.next_part(&|_| None) {
        assert!(b.take_part(sent(part), NOW));
    }
    a.handover_out(&run);
    assert_eq!(b.group_avatar("kept"), Some(png("A")));
    // Meanwhile, each on one of the two only.
    for (id, picture) in [("given", Some(png("B"))), ("taken", None)] {
        a.set_group_avatar(id, picture);
        a.tell_group(id, GroupNews::Picture, NOW);
    }
    b.set_group_avatar("there", Some(png("C")));
    b.tell_group("there", GroupNews::Picture, NOW);
    b.rename_group("named", "after");
    b.tell_group("named", GroupNews::Renamed { name: "after" }, NOW);
    // The list of one went on, which has the group as a whole taken from there.
    let admin = GroupAdmin {
        epoch_seq: 3,
        admin_key: "k".into(),
        admin_identity_key: "me".into(),
        creator_admin_key: None,
    };
    for id in ["there", "named", "kept"] {
        a.groups.get_mut(id).unwrap().admin = Some(admin.clone());
    }
    a.heard_from_linked("linked", NOW);
    let mut news = a.begin_handover(NOW + 60).unwrap();
    while let Some(part) = news.next_part(&|_| None) {
        assert!(b.take_part(sent(part), NOW + 60));
    }
    let pictures = all.map(|id| b.group_avatar(id));
    let (first, given, chosen) = (Some(png("A")), Some(png("B")), Some(png("C")));
    assert_eq!(pictures, [first.clone(), given, None, chosen, first]);
    assert_eq!(b.groups["named"].name, "after");
    assert_eq!(b.groups["named"].admin, Some(admin));
}

/// Another device of ours, or the contact for both, deletes a chat while its older messages are on
/// their way here: they do not bring it back, and what was written after that is there.
#[test]
fn a_chat_deleted_elsewhere_does_not_come_back_with_the_rest() {
    let mut a = primary(3, 9000);
    hand(&mut a);
    let mut run = a.begin_handover(NOW).unwrap();
    let mut b = linked(&a);
    b.take_part(sent(run.next_part(&|_| None).unwrap()), NOW);
    let upto = a.conversation_upto("peer1", NOW);
    b.conversation_deleted_by_us("peer1", Some(&upto));
    assert!(ids(&b, "peer1").is_empty());
    b.record(
        "peer1",
        Direction::Incoming,
        "later",
        "hello again",
        NOW + 5,
    );
    while let Some(part) = run.next_part(&|_| None) {
        b.take_part(sent(part), NOW);
    }
    assert_eq!(ids(&b, "peer1"), ["later"]);
    assert_eq!(ids(&b, "peer0").len(), 9000);
}

/// A missed call under messages nobody has read does not make them read on the new device.
#[test]
fn what_is_new_above_a_missed_call_is_new_on_the_linked_device_too() {
    let mut a = primary(1, 0);
    hand(&mut a);
    a.record("peer0", Direction::Incoming, "old", "read", NOW - 30);
    a.mark_seen_receipted("peer0", &["old".into()]);
    a.record("peer0", Direction::Incoming, "new", "call me", NOW - 20);
    a.record_call_event("peer0", "Missed call", NOW - 10);
    let mut b = linked(&a);
    let mut run = a.begin_handover(NOW).unwrap();
    for part in all_parts(&mut run) {
        assert!(b.take_part(part, NOW));
    }
    assert_eq!((a.unread_count("peer0"), b.unread_count("peer0")), (1, 1));
}

/// What the person set is so on the new device with the first part, and what they read on another
/// one meanwhile is read here when it comes.
#[test]
fn what_is_set_and_what_was_read_elsewhere_holds_for_what_is_handed_over() {
    let mut a = primary(3, 9000);
    a.set_here(OwnSetting::Receipts { on: false });
    a.set_for_contact("name0", |pin| pin.muted_until = Some(NOW * 2));
    a.picture_set_here();
    hand(&mut a);
    let mut run = a.begin_handover(NOW).unwrap();
    let mut b = linked(&a);
    let first = sent(run.next_part(&|_| None).unwrap());
    b.take_own(first.base().unwrap());
    b.take_part(first, NOW);
    assert_eq!(b.person_shows().0, Some(false));
    assert_eq!(b.contacts["name0"].muted_until, Some(NOW * 2));
    assert!(b.picture_set().is_some() && b.picture_set() == a.picture_set());
    assert!(!ids(&b, "peer0").contains(&"0-0".to_string()));
    b.read_elsewhere("peer0", &["0-0".to_string()]);
    while let Some(part) = run.next_part(&|_| None) {
        b.take_part(sent(part), NOW);
    }
    let read = |id: &str| b.message("peer0", id).unwrap().seen_receipted;
    assert!(read("0-0") && !read("0-2"));
}

/// A device older than 0.1.76 gets everything in one piece, so there is no key to seal parts
/// under. Nothing is due to it, whatever is heard from it, and it holds up no other device.
#[test]
fn a_device_that_takes_no_parts_does_not_stand_before_one_that_does() {
    let mut a = primary(1, 3);
    hand(&mut a);
    let handing = a.handing.clone();
    a.expect_linked("older", NOW);
    a.handing.extend(handing);
    a.handing.remove(0);
    assert_eq!(a.handing[0].device, "older");
    assert!(a.heard_from_linked("older", NOW), "it is there");
    let mut run = a.begin_handover(NOW + 60).unwrap();
    assert_eq!(run.key, a.handing[1].key);
    let mut b = linked(&a);
    b.begin_taking(Taking::new(run.key.clone(), NOW));
    all_parts(&mut run).into_iter().for_each(|part| {
        assert!(b.take_part(part, NOW));
    });
    a.handover_out(&run);
    assert_eq!(ids(&b, "peer0").len(), 3);
    assert_eq!(a.handover_due(), None);
}

/// A relay (or what is in front of it) that takes only the smallest parts, and a sticker that is
/// larger than one of those: it is left out, and the parts have an end.
#[test]
fn a_sticker_that_fits_no_part_is_left_out() {
    let mut a = primary(1, 3);
    hand(&mut a);
    let mut run = a.begin_handover(NOW).unwrap();
    while a.handover_in_smaller_parts(&run) {
        run = a.begin_handover(NOW).unwrap();
    }
    let sticker = |byte: u8, size: usize| {
        Arc::new(Sticker {
            w: 9,
            h: 9,
            webp: vec![byte; size],
        })
    };
    let all = [sticker(1, 900), sticker(2, 60_000), sticker(3, 900)];
    run.with_own_stickers(all.iter().map(|s| s.reference()).collect());
    let picture = |r: &StickerRef| all.iter().find(|s| s.reference().hash == r.hash).cloned();
    let mut brought = Vec::new();
    for _ in 0..20 {
        let Some(part) = run.next_part(&picture) else {
            break;
        };
        brought.extend(part.stickers.iter().map(|s| s.webp[0]));
    }
    assert!(run.next_part(&picture).is_none(), "parts without an end");
    brought.sort_unstable();
    assert_eq!(brought, [1, 3]);
}

/// The role goes to another device and comes back: whatever was due to a device linked here before
/// that is not taken up again, nor is that device judged by it.
#[test]
fn what_is_due_to_a_new_device_goes_with_the_role() {
    let mut a = primary(1, 3);
    hand(&mut a);
    let week = 8 * 86_400;
    assert_eq!(a.never_opened(1 + week).len(), 1);
    a.set_self_device("2", false);
    assert_eq!(a.handover_due(), None);
    a.set_self_device("0", true);
    assert!(a.never_opened(1 + week).is_empty());
}

/// Opened for a moment at a time on a slow line, the primary begins run after run and gets none
/// out, until it has a minute.
#[test]
fn a_run_is_found_after_many_that_never_got_out() {
    let mut a = primary(1, 3);
    hand(&mut a);
    for _ in 0..11 {
        a.begin_handover(NOW).unwrap();
    }
    let part = a.begin_handover(NOW).unwrap().next_part(&|_| None).unwrap();
    let mut b = linked(&a);
    let t = b.taking().unwrap();
    let looked = (0..40).position(|n| t.where_to_look(n).contains(&(part.run, 0)));
    assert!(looked.is_some(), "never looked for");
    // Those that follow at once, as they do nearly always, are looked for first.
    assert_eq!([0, 1, 2, 3].map(|n| t.where_to_look(n)[1].0), [1, 2, 3, 4]);
    assert!(b.take_part(sent(part), NOW));
}
