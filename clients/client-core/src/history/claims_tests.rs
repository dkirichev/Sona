//! Whose a device is (`claims`): a key belongs to the device whose signing key it vouches for.
//!
//! Bob's history throughout. A key `x` goes with the signing key `x/sig`, and with no other;
//! max is another account, whose signing key is `max/sig`.

use super::claims::PAIRS_KEPT;
use super::*;
use crate::multidevice::{ResolvedDevices, RosterUpdate};

pub(super) fn device(id: &str, key: &str, signer: &str) -> RosterDevice {
    RosterDevice {
        device_id: id.into(),
        identity_key: key.into(),
        signing_key: signer.into(),
    }
}

/// `key`, with the signing key that is really its own.
pub(super) fn own(id: &str, key: &str) -> RosterDevice {
    device(id, key, &format!("{key}/sig"))
}

/// `key` beside a signing key it does not go with: max's.
pub(super) fn mispaired(id: &str, key: &str) -> RosterDevice {
    device(id, key, "max/sig")
}

/// A verified resolve: the first of `devices` is the account's primary.
pub(super) fn roster(
    binding_seq: u64,
    seq: u64,
    devices: &[RosterDevice],
) -> (ResolvedDevices, RosterUpdate) {
    let primary_key = devices[0].identity_key.clone();
    let resolved = ResolvedDevices {
        primary_key: primary_key.clone(),
        roster_seq: Some(seq),
        devices: devices.to_vec(),
        proven: Vec::new(),
    };
    let update = RosterUpdate::Verified {
        binding_seq,
        seq,
        primary_key,
        devices: devices.to_vec(),
    };
    (resolved, update)
}

/// A verified resolve of an account that publishes no roster.
pub(super) fn no_roster(
    binding_seq: u64,
    primary: RosterDevice,
) -> (ResolvedDevices, RosterUpdate) {
    let primary_key = primary.identity_key.clone();
    let resolved = ResolvedDevices {
        primary_key: primary_key.clone(),
        roster_seq: None,
        devices: vec![primary],
        proven: Vec::new(),
    };
    (
        resolved,
        RosterUpdate::Absent {
            primary_key,
            binding_seq,
        },
    )
}

pub(super) fn learn(h: &mut History, name: &str, found: &(ResolvedDevices, RosterUpdate)) {
    h.apply_resolved(name, &found.0, &found.1).unwrap();
}

/// Bob, on his one device, with carol a verified contact.
pub(super) fn bobs() -> History {
    let mut h = History::new();
    h.know_this_device("bob", "bob/sig");
    h.pin_contact("carol", "carol", true);
    h
}

/// A roster that pairs `key` with max's signing key; its second device is max's phone.
pub(super) fn mispaired_on(key: &str) -> (ResolvedDevices, RosterUpdate) {
    roster(0, 0, &[mispaired("0", key), mispaired("m1", "max-phone")])
}

pub(super) fn text(device: &str, name: &str, body: &str) -> InboundEvent {
    InboundEvent::Message {
        sender_identity_key: device.into(),
        sender_username: name.into(),
        msg_id: format!("{device}:{body}"),
        body: body.into(),
        sent_at: 1_000,
        reply: None,
        expire_secs: None,
        forwarded: false,
        sticker: None,
    }
}

/// `event` as the app takes it: held if its sender is not placed yet, or calls itself what
/// nothing connects with it, until the name it gives was looked up (`found`). Returns whether
/// it was held.
pub(super) fn arrives(
    h: &mut History,
    event: InboundEvent,
    found: &(ResolvedDevices, RosterUpdate),
) -> bool {
    let (device, name) = event.attribution_claim().unwrap();
    h.note_introduction(device, name);
    let held = h
        .device_resolution_candidate(device, name)
        .or_else(|| h.name_to_check(device, name));
    if let Some(name) = &held {
        learn(h, name, found);
    }
    h.apply(&event);
    held.is_some()
}

pub(super) fn bodies(h: &History, peer: &str) -> Vec<String> {
    h.messages(peer).iter().map(|m| m.body.clone()).collect()
}

pub(super) fn group(h: &mut History, id: &str, members: &[(&str, &str)]) {
    let members = members
        .iter()
        .map(|(name, key)| GroupMember {
            username: (*name).into(),
            identity_key: (*key).into(),
        })
        .collect();
    h.groups.insert(
        id.into(),
        GroupRecord {
            members,
            ..GroupRecord::default()
        },
    );
}

/// What the vault holds after a round trip — and, with `older`, without the fields that hold key
/// pairs.
pub(super) fn reopened(h: &History, older: bool) -> History {
    let mut v = serde_json::to_value(h).unwrap();
    if older {
        for field in ["bound_keys", "introduced", "self_signing_key"] {
            v.as_object_mut().unwrap().remove(field);
        }
    }
    serde_json::from_value(v).unwrap()
}

// ── What is refused ──────────────────────────────────────────────────────────────

/// A contact's devices are the ones listed with the contact's signing key, whether the contact's
/// own binding was never looked at, or was, or their roster is pinned.
#[test]
fn a_contacts_devices_are_those_their_signing_key_lists() {
    let known = [
        None,
        Some(no_roster(0, own("0", "carol"))),
        Some(roster(
            0,
            0,
            &[own("0", "carol"), own("c1", "carol-laptop")],
        )),
    ];
    for carols in known {
        let mut h = bobs();
        if let Some(found) = &carols {
            learn(&mut h, "carol", found);
        }
        h.apply(&text("max-old-phone", "max", "hello"));
        learn(&mut h, "max", &mispaired_on("carol"));
        assert!(h.roster_disputed("max"));
        assert_eq!(h.attribute_device("max-phone"), "max-phone");
        h.apply(&text("max-phone", "max", "x"));
        assert!(bodies(&h, "carol").is_empty());
        assert_eq!(h.contacts_sharing("carol", "carol"), Vec::<String>::new());
        // Carol herself, and what is hers, is as it was.
        h.apply(&text("carol", "carol", "it is me"));
        assert_eq!(bodies(&h, "carol"), ["it is me"]);
        let laptop = carols.is_some_and(|(found, _)| found.devices.len() > 1);
        assert_eq!(h.device_owner("carol-laptop"), laptop.then_some("carol"));
        assert!(!h.roster_disputed("carol"));
    }
}

/// Self-sync is taken from the devices our own signing key lists, and from no other.
#[test]
fn our_devices_are_those_our_signing_key_lists() {
    // On a single device; on a primary with a linked one; on the linked one.
    let pinned = |h: &mut History| {
        let ours = [own("0", "bob"), own("b1", "bob-laptop")];
        learn(h, "bob", &roster(0, 0, &ours));
    };
    let single = bobs();
    let mut primary = bobs();
    pinned(&mut primary);
    let mut linked = History::new();
    linked.pin_contact("carol", "carol", true);
    linked.set_self_device("b1", false);
    linked.set_self_primary_key("bob");
    pinned(&mut linked);
    linked.know_this_device("bob-laptop", "bob-laptop/sig");

    for (mut h, others) in [(single, false), (primary, true), (linked, true)] {
        group(&mut h, "g", &[("bob", "bob"), ("carol", "carol")]);
        h.apply(&text("carol", "carol", "hi"));
        learn(&mut h, "max", &mispaired_on("bob"));
        assert!(!h.is_own_device("max-phone"));
        assert_eq!(h.is_own_device("bob-laptop"), others);

        let from = || "max-phone".to_string();
        // (What it does to a group waits there, unseen.)
        let state = |h: &History| {
            let mut state = serde_json::to_value(h).unwrap();
            state.as_object_mut().unwrap().remove("held_group_content");
            state
        };
        let before = state(&h);
        for event in [
            InboundEvent::SelfSentText {
                sender_identity_key: from(),
                peer_key: "carol".into(),
                peer_username: "carol".into(),
                msg_id: "x".into(),
                body: "x".into(),
                sent_at: 1_000,
                reply: None,
                expire_secs: None,
                forwarded: false,
                after: None,
                sticker: None,
            },
            InboundEvent::SelfTimerUpdate {
                sender_identity_key: from(),
                peer_key: "carol".into(),
                disappearing_secs: Some(5),
                set: None,
            },
            InboundEvent::SelfReadSeen {
                sender_identity_key: from(),
                peer_key: "carol".into(),
                ids: vec!["carol:hi".into()],
            },
            InboundEvent::SelfReaction {
                sender_identity_key: from(),
                peer_key: "carol".into(),
                target_msg_id: "carol:hi".into(),
                emoji: "👍".into(),
                add: true,
            },
            InboundEvent::SelfMessagePinned {
                sender_identity_key: from(),
                peer_key: "carol".into(),
                msg_id: "carol:hi".into(),
                pin: true,
            },
            InboundEvent::SelfProfileUpdate {
                sender_identity_key: from(),
                avatar: Some("data:image/png;base64,AAAA".into()),
                set: None,
            },
            InboundEvent::ForwardedIncoming {
                sender_identity_key: from(),
                from_key: "carol".into(),
                from_username: "carol".into(),
                msg_id: "y".into(),
                body: "x".into(),
                sent_at: 1_000,
                reply: None,
                attachment: None,
                expire_secs: None,
                sticker: None,
            },
            InboundEvent::GroupMemberLeft {
                sender_identity_key: from(),
                group_id: "g".into(),
                epoch: None,
            },
        ] {
            h.apply(&event);
            assert_eq!(state(&h), before, "{event:?}");
        }
    }
}

/// A device goes with the roster that has its own signing key: a contact's linked device, a
/// contact's only one, and ours — whatever another roster lists, now or no longer.
#[test]
fn a_device_goes_with_the_roster_that_has_its_signing_key() {
    let mut h = bobs();
    h.pin_contact("max", "max", false);
    h.pin_contact("dave", "dave", false);
    learn(
        &mut h,
        "carol",
        &roster(0, 0, &[own("0", "carol"), own("c1", "carol-laptop")]),
    );
    learn(
        &mut h,
        "bob",
        &roster(0, 0, &[own("0", "bob"), own("b1", "bob-laptop")]),
    );
    let maxs = device("0", "max", "max/sig");
    let taken = [
        maxs.clone(),
        mispaired("m1", "carol-laptop"),
        mispaired("m2", "dave"),
        mispaired("m3", "bob-laptop"),
        mispaired("m4", "bob"),
        mispaired("m5", "max-phone"),
    ];
    let check = |h: &mut History, n: &str| {
        assert_eq!(h.attribute_device("carol-laptop"), "carol");
        assert_eq!(h.attribute_device("dave"), "dave");
        assert!(h.is_own_device("bob-laptop"));
        h.apply(&text("carol-laptop", "carol", n));
        h.apply(&text("dave", "dave", n));
        assert!(bodies(h, "max").is_empty());
        assert!(bodies(h, "carol").contains(&n.to_string()));
        assert!(bodies(h, "dave").contains(&n.to_string()));
    };
    learn(&mut h, "max", &roster(0, 0, &taken));
    check(&mut h, "one");
    // What is max's own is still max's.
    assert_eq!(h.attribute_device("max-phone"), "max");
    learn(&mut h, "max", &roster(0, 1, &[maxs]));
    check(&mut h, "two");
}

/// The same with the other roster seen first — a contact's laptop bob has not heard of yet.
/// Where nothing is proven, what it says of itself decides, before and after its account's
/// roster is known.
#[test]
fn a_device_on_two_rosters_is_whose_it_says() {
    let carols = roster(0, 0, &[own("0", "carol"), own("c1", "carol-laptop")]);
    let maxs = roster(
        0,
        0,
        &[
            device("0", "max", "max/sig"),
            mispaired("m1", "carol-laptop"),
        ],
    );
    for carols_first_word_after_her_roster in [false, true] {
        let mut h = bobs();
        h.pin_contact("max", "max", false);
        learn(&mut h, "max", &maxs);
        if carols_first_word_after_her_roster {
            learn(&mut h, "carol", &carols);
        }
        let held = arrives(
            &mut h,
            text("carol-laptop", "carol", "from my laptop"),
            &carols,
        );
        assert_eq!(held, !carols_first_word_after_her_roster);
        assert_eq!(bodies(&h, "carol"), ["from my laptop"]);
        assert!(bodies(&h, "max").is_empty());
        // The other roster seen again changes nothing.
        learn(&mut h, "max", &maxs);
        assert_eq!(h.attribute_device("carol-laptop"), "carol");
    }
}

/// A group's member who is nobody's contact speaks there through the devices their own signing
/// key lists.
#[test]
fn a_member_speaks_through_the_devices_their_signing_key_lists() {
    let mut h = bobs();
    h.pin_contact("max", "max", false);
    group(
        &mut h,
        "g",
        &[("bob", "bob"), ("dave", "dave"), ("max", "max")],
    );
    let said = |device: &str| InboundEvent::GroupMessage {
        sender_identity_key: device.into(),
        group_id: "g".into(),
        msg_id: format!("from {device}"),
        body: "x".into(),
        sent_at: 1_000,
        expire_secs: None,
        reply: None,
        forwarded: false,
        after: None,
        epoch: None,
        sticker: None,
    };
    learn(&mut h, "max", &mispaired_on("dave"));
    h.apply(&said("max-phone"));
    assert!(h.group("g").unwrap().messages.is_empty());
    // Dave's own laptop does.
    learn(
        &mut h,
        "dave",
        &roster(0, 0, &[own("0", "dave"), own("d1", "dave-laptop")]),
    );
    h.apply(&said("dave-laptop"));
    let shown = &h.group("g").unwrap().messages;
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].sender.as_deref(), Some("dave"));
}

/// What another group lists says nothing in this one: a member's devices speak for them here
/// whatever is listed there.
#[test]
fn another_groups_list_changes_nothing_in_this_one() {
    let said = |device: &str, n: &str| InboundEvent::GroupMessage {
        sender_identity_key: device.into(),
        group_id: "g".into(),
        msg_id: format!("{device} {n}"),
        body: n.into(),
        sent_at: 1_000,
        expire_secs: None,
        reply: None,
        forwarded: false,
        after: None,
        epoch: None,
        sticker: None,
    };
    let mut h = bobs();
    h.pin_contact("max", "max", false);
    let members = [
        ("bob", "bob"),
        ("carol", "carol"),
        ("dave", "dave"),
        ("max", "max"),
    ];
    group(&mut h, "g", &members);
    for name in ["carol", "dave"] {
        let laptop = own("l1", &format!("{name}-laptop"));
        learn(&mut h, name, &roster(0, 0, &[own("0", name), laptop]));
    }
    let listed = [
        ("bob", "bob"),
        ("max", "dave"),
        ("x", "max"),
        ("y", "carol-laptop"),
        ("z", "carol"),
        ("w", "dave-laptop"),
    ];
    group(&mut h, "maxs", &listed);
    let taken = [
        device("0", "max", "max/sig"),
        mispaired("m1", "dave"),
        mispaired("m2", "dave-laptop"),
    ];
    learn(&mut h, "max", &roster(0, 0, &taken));
    // Accepted as a new contact on a member's key: still not that member.
    h.pin_contact("mal2", "dave", false);
    learn(&mut h, "mal2", &mispaired_on("dave"));
    let all = ["carol", "carol-laptop", "dave", "dave-laptop", "max"];
    for from in all.into_iter().chain(["max-phone"]) {
        h.apply(&said(from, "hi"));
    }
    let shown: Vec<_> = h.group("g").unwrap().messages.iter().collect();
    let senders: Vec<_> = shown.iter().map(|m| m.sender.clone().unwrap()).collect();
    assert_eq!(senders, ["carol", "carol", "dave", "dave", "max"]);
}

/// A member renamed since the group was made (its list has the old name) who linked a laptop
/// under the new one: the laptop speaks for them once the old name was looked up.
#[test]
fn a_renamed_members_new_device_speaks_for_them() {
    let mut h = bobs();
    group(&mut h, "g", &[("bob", "bob"), ("dave", "dave")]);
    let laptop = [own("0", "dave"), own("d1", "dave-laptop")];
    learn(&mut h, "davy", &roster(0, 0, &laptop));
    let speaks = |h: &History| h.group_sender("g", "dave-laptop") == "dave";
    assert!(!speaks(&h));
    h.apply(&InboundEvent::GroupMessage {
        sender_identity_key: "dave-laptop".into(),
        group_id: "g".into(),
        msg_id: "early".into(),
        body: "x".into(),
        sent_at: 1_000,
        expire_secs: None,
        reply: None,
        forwarded: false,
        after: None,
        epoch: None,
        sticker: None,
    });
    // What came meanwhile is shown once every member was looked at.
    let look = h.next_look().unwrap();
    let found = [("dave".to_string(), no_roster(1, own("0", "dave")))];
    assert_eq!(h.conclude_look(&look, Some(&found), 1_010).len(), 1);
    assert!(speaks(&h));
    assert_eq!(h.group("g").unwrap().messages[0].msg_id, "early");
    // Also after the old name has a new owner.
    learn(&mut h, "dave", &no_roster(2, own("0", "zoe")));
    assert!(speaks(&h));
}

/// What waited for the membership to arrive is released as its own member's only.
#[test]
fn what_waited_is_released_as_its_own_members() {
    let mut h = bobs();
    learn(&mut h, "max", &mispaired_on("dave"));
    assert_eq!(h.attribute_device("max-phone"), "dave");
    let said = |device: &str| InboundEvent::GroupMessage {
        sender_identity_key: device.into(),
        group_id: "g".into(),
        msg_id: format!("from {device}"),
        body: "x".into(),
        sent_at: 1_000,
        expire_secs: None,
        reply: None,
        forwarded: false,
        after: None,
        epoch: None,
        sticker: None,
    };
    h.apply_at(&said("max-phone"), 1_000);
    h.apply_at(&said("dave"), 1_001);
    group(&mut h, "g", &[("bob", "bob"), ("dave", "dave")]);
    h.release_after_epoch("g", None, 1_002);
    let shown = &h.group("g").unwrap().messages;
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].msg_id, "from dave");
}

/// A name whose key comes with another signing key than before is refused, whether it publishes
/// a roster or not; what was pinned stays.
#[test]
fn a_key_with_another_signing_key_than_before_is_refused() {
    let firsts = [
        no_roster(0, own("0", "carol")),
        roster(0, 3, &[own("0", "carol"), own("c1", "carol-laptop")]),
    ];
    for first in &firsts {
        let mut h = bobs();
        learn(&mut h, "carol", first);
        let mut h = reopened(&h, false);
        for (mut found, mut update) in
            [mispaired_on("carol"), no_roster(2, mispaired("0", "carol"))]
        {
            if let RosterUpdate::Verified {
                binding_seq, seq, ..
            } = &mut update
            {
                (*binding_seq, *seq) = (2, 4);
                found.roster_seq = Some(4);
            }
            let before = serde_json::to_value(&h).unwrap();
            assert_eq!(
                h.apply_resolved("carol", &found, &update),
                Err(PinRefused::OtherSigner {
                    username: "carol".into()
                })
            );
            assert_eq!(serde_json::to_value(&h).unwrap(), before);
            assert_eq!(h.attribute_device("max-phone"), "max-phone");
        }
        // A name with a new owner, with keys of their own, is a key change as ever.
        learn(&mut h, "carol", &no_roster(2, own("0", "zoe")));
    }
}

/// A name has a new owner, whose roster has a device of the old one's: it stays where it is, and
/// ours ours.
#[test]
fn a_device_stays_when_a_name_it_was_listed_under_changes_hands() {
    let mut h = bobs();
    learn(&mut h, "carol", &no_roster(0, own("0", "carol")));
    h.apply(&InboundEvent::Renamed {
        sender_identity_key: "carol".into(),
        new_username: "caz".into(),
    });
    assert!(h.remember_name("caz", &no_roster(0, own("0", "carol")).0));
    for old in ["carol", "bob"] {
        let maxs = roster(2, 0, &[device("0", "max", "max/sig"), own("c7", old)]);
        learn(&mut h, "carol", &maxs);
        assert_eq!(h.attribute_device(old), old);
    }
    h.apply(&text("carol", "caz", "still me"));
    assert_eq!(bodies(&h, "carol"), ["still me"]);
}

/// A roster with one key twice: the account's signing key is the primary record's.
#[test]
fn a_key_listed_twice_goes_by_the_primary_record() {
    let twice = |key: &str| {
        let (mut found, _) = mispaired_on(key);
        found.devices.insert(0, own("c7", key));
        let update = RosterUpdate::Verified {
            binding_seq: 2,
            seq: 0,
            primary_key: key.into(),
            devices: found.devices.clone(),
        };
        (found, update)
    };
    let mut h = bobs();
    learn(&mut h, "carol", &no_roster(0, own("0", "carol")));
    let (found, update) = twice("carol");
    assert!(h.apply_resolved("carol", &found, &update).is_err());
    learn(&mut h, "bobs-old-name", &twice("bob"));
    assert!(!h.is_own_device("max-phone"));
    learn(&mut h, "max", &twice("carol"));
    assert_eq!(h.attribute_device("max-phone"), "max-phone");
}

/// However often a name's keys change: the pair it had for a contact's or a member's key is
/// remembered as long as somebody is known here under that key.
#[test]
fn the_pair_of_a_known_key_is_not_forgotten() {
    for contact in [true, false] {
        let mut h = bobs();
        if !contact {
            h.remove_contact("carol");
            group(&mut h, "g", &[("bob", "bob"), ("carol", "carol")]);
        }
        learn(&mut h, "carol", &no_roster(0, own("0", "carol")));
        for n in 1..=9 {
            learn(&mut h, "carol", &no_roster(n, own("0", &format!("m{n}"))));
        }
        assert!(h.bound_keys["carol"].len() <= PAIRS_KEPT + 1);
        let last = no_roster(10, mispaired("0", "carol"));
        assert!(h.apply_resolved("carol", &last.0, &last.1).is_err());
    }
}

/// A member known here under a new name, by their own word: what the old one publishes now does
/// not speak for them.
#[test]
fn an_old_name_does_not_speak_for_a_member_known_by_another() {
    let mut h = bobs();
    group(&mut h, "g", &[("bob", "bob"), ("dave", "dave")]);
    h.pin_contact("davy", "dave", false);
    learn(&mut h, "davy", &no_roster(0, own("0", "dave")));
    h.apply(&text("dave", "davy", "hello"));
    learn(&mut h, "dave", &mispaired_on("dave"));
    assert_eq!(h.group_sender("g", "max-phone"), "max-phone");
    assert_eq!(h.group_sender("g", "dave"), "dave");
}

/// A key bob had never heard of, seen on max's roster first; then its holder turns up, as a
/// contact or by writing: their devices are theirs, and max's are not.
#[test]
fn the_holder_of_a_key_is_believed_about_it() {
    let carols = roster(0, 0, &[own("0", "carol"), own("c1", "carol-laptop")]);
    for writes_first in [false, true] {
        let mut h = History::new();
        h.know_this_device("bob", "bob/sig");
        h.pin_contact("max", "max-old-phone", false);
        learn(&mut h, "max", &mispaired_on("carol"));
        // Nothing here speaks against it yet.
        assert_eq!(h.attribute_device("max-phone"), "carol");
        if writes_first {
            assert!(arrives(
                &mut h,
                text("carol", "carol", "hello bob"),
                &no_roster(0, own("0", "carol"))
            ));
            assert!(h.request_pending_for_key("carol"));
            assert_eq!(h.attribute_device("max-phone"), "max-phone");
            assert!(h.accept_request("carol"));
        } else {
            h.pin_contact("carol", "carol", false);
        }
        assert_eq!(h.attribute_device("max-phone"), "max-phone");
        h.apply(&text("max-phone", "max", "x"));
        learn(&mut h, "carol", &carols);
        assert!(!h.roster_disputed("carol"));
        h.apply(&text("carol-laptop", "carol", "me too"));
        let wanted: &[&str] = if writes_first {
            &["hello bob", "You accepted the message request", "me too"]
        } else {
            &["me too"]
        };
        assert_eq!(bodies(&h, "carol"), wanted);
    }
}

/// Two contacts on one key: neither's other devices speak for it until its holder says which
/// name is theirs.
#[test]
fn two_contacts_on_one_key_wait_for_its_holder() {
    let mut h = History::new();
    h.know_this_device("bob", "bob/sig");
    h.pin_contact("max", "carol", false);
    learn(&mut h, "max", &mispaired_on("carol"));
    assert_eq!(h.attribute_device("max-phone"), "carol");
    h.pin_contact("carol", "carol", false);
    learn(
        &mut h,
        "carol",
        &roster(0, 0, &[own("0", "carol"), own("c1", "carol-laptop")]),
    );
    assert_eq!(h.attribute_device("max-phone"), "max-phone");
    assert_eq!(h.attribute_device("carol-laptop"), "carol-laptop");
    h.apply(&text("carol", "carol", "it is me"));
    assert_eq!(h.attribute_device("max-phone"), "max-phone");
    assert_eq!(h.attribute_device("carol-laptop"), "carol");
}

/// The key of a contact, offered under another name, is refused before it becomes a contact —
/// unless it is the same account's.
#[test]
fn a_contacts_key_under_another_name_is_not_a_new_contact() {
    let mut h = bobs();
    learn(&mut h, "carol", &no_roster(0, own("0", "carol")));
    learn(&mut h, "max", &mispaired_on("carol"));
    assert_eq!(h.contacts_sharing("max", "carol"), ["carol"]);
    assert_eq!(h.borrowed_key("max", "carol"), Some("carol".into()));
    learn(&mut h, "caz", &no_roster(0, own("0", "carol")));
    assert_eq!(h.borrowed_key("caz", "carol"), None);
}

/// Carol's old name with a new owner, max, whose roster has carol's key among his devices.
fn old_name_of_max() -> (ResolvedDevices, RosterUpdate) {
    roster(
        2,
        0,
        &[
            device("0", "max", "max/sig"),
            mispaired("m1", "max-phone"),
            mispaired("m2", "carol"),
        ],
    )
}

/// What a contact's key was bound to is remembered, and counts before what the contact's old name
/// publishes since it has a new owner.
#[test]
fn what_a_name_was_bound_to_counts_before_what_it_publishes_now() {
    let known = [
        no_roster(0, own("0", "carol")),
        roster(0, 0, &[own("0", "carol"), own("c1", "carol-laptop")]),
    ];
    for carols in known {
        let mut h = bobs();
        learn(&mut h, "carol", &carols);
        h.apply(&text("carol", "carol", "it is me"));
        group(&mut h, "g", &[("bob", "bob"), ("carol", "carol")]);
        let taken = old_name_of_max();
        arrives(&mut h, text("max-phone", "carol", "x"), &taken);
        let next = text("max-phone", "max", "y");
        arrives(&mut h, next, &mispaired_on("carol"));
        assert!(h.contact_verified("carol"));
        assert_eq!(bodies(&h, "carol"), ["it is me"]);
        assert_eq!(h.attribute_device("max-phone"), "max-phone");
        assert_eq!(h.group_sender("g", "max-phone"), "max-phone");
        // Nor is the key free to be added under max's name.
        assert_eq!(h.borrowed_key("max", "carol"), Some("carol".into()));
        h.apply(&text("carol", "caz", "still me"));
        assert_eq!(bodies(&h, "carol"), ["it is me", "still me"]);
    }
}

/// Carol takes back a name that had another owner meanwhile: the pair it is bound to is the one
/// it always had, so she is not refused as somebody else.
#[test]
fn an_owner_who_takes_a_name_back_is_not_refused() {
    let mut h = bobs();
    learn(&mut h, "carol", &no_roster(0, own("0", "carol")));
    learn(&mut h, "carol", &old_name_of_max());
    let laptop = own("c1", "carol-laptop");
    for back in [
        no_roster(4, own("0", "carol")),
        roster(4, 0, &[own("0", "carol"), laptop]),
    ] {
        let mut h = h.clone();
        assert_eq!(h.apply_resolved("carol", &back.0, &back.1), Ok(()));
        assert_eq!(h.attribute_device("carol"), "carol");
        assert_eq!(h.attribute_device("max-phone"), "max-phone");
        let linked = back.0.devices.len() > 1;
        assert_eq!(h.device_owner("carol-laptop"), linked.then_some("carol"));
    }
}

/// A pair known only from a pinned roster is kept when that history is
/// opened — the next look at the name replaces the roster — and by a device that is given it.
#[test]
fn the_pair_in_a_pinned_roster_is_kept() {
    let mut h = bobs();
    let carols = [own("0", "carol"), own("c1", "carol-laptop")];
    learn(&mut h, "carol", &roster(0, 0, &carols));
    // Not of a name nobody here is known by with that key.
    learn(&mut h, "eve", &mispaired_on("dave"));
    let vault = [7; 32];
    let mut h = History::open(&vault, &reopened(&h, true).seal(&vault));
    h.know_this_device("bob", "bob/sig");
    assert!(!h.bound_keys.contains_key("eve"));
    // A device of ours that knows the name only since it has its new owner.
    let mut linked = bobs();
    learn(&mut linked, "carol", &old_name_of_max());
    linked.merge_from(&History::import_plaintext(&h.export_plaintext()).unwrap());
    learn(&mut h, "carol", &old_name_of_max());
    for mut h in [h, linked] {
        learn(&mut h, "max", &mispaired_on("carol"));
        assert!(h.roster_disputed("max"));
        h.apply(&text("max-phone", "max", "x"));
        assert!(bodies(&h, "carol").is_empty());
    }
}
