//! Contacts, members and our own devices (`claims`) through renames, links, primary transfers and
//! histories of older versions.

use super::claims_tests::*;
use super::*;

/// A contact who changed their username (same keys) and then linked a laptop: attributed
/// under the new name, whether bob was told of the change, had asked for the old name since
/// this version runs, or neither (then after asking for it once).
#[test]
fn a_renamed_contacts_new_device_is_theirs() {
    let caz = roster(0, 0, &[own("0", "carol"), own("c1", "carol-laptop")]);
    for (told, asked) in [(true, true), (true, false), (false, true), (false, false)] {
        let mut h = bobs();
        if asked {
            learn(&mut h, "carol", &no_roster(0, own("0", "carol")));
        }
        if told {
            h.apply(&InboundEvent::Renamed {
                sender_identity_key: "carol".into(),
                new_username: "caz".into(),
            });
            assert_eq!(h.names_to_remember(), ["caz"]);
            assert!(h.remember_name("caz", &caz.0));
            assert_eq!(h.pinned_contact_key("caz"), Some("carol"));
        }
        learn(&mut h, "caz", &caz);
        if !told && !asked {
            assert_eq!(h.attribute_device("carol-laptop"), "carol-laptop");
            assert_eq!(h.names_to_settle(), ["carol"]);
            assert_eq!(h.names_to_settle(), Vec::<String>::new());
            // The old name is released, and still bound to the same pair.
            learn(&mut h, "carol", &no_roster(1, own("0", "carol")));
        }
        assert_eq!(h.names_to_settle(), Vec::<String>::new());
        assert!(!h.roster_disputed("caz"));
        h.apply(&text("carol-laptop", "caz", "new laptop"));
        assert_eq!(bodies(&h, "carol"), ["new laptop"], "{told} {asked}");
    }
}

/// A contact's primary role moves to their laptop (the account's key pair changes, the
/// devices do not), then a device is added and another removed.
#[test]
fn a_contacts_devices_follow_their_roster_through_a_primary_transfer() {
    let mut h = bobs();
    let laptop = own("c1", "carol-laptop");
    learn(
        &mut h,
        "carol",
        &roster(0, 0, &[own("0", "carol"), laptop.clone()]),
    );
    h.apply(&text("carol", "carol", "from the phone"));
    let moved = [own("0", "carol-laptop"), own("c0", "carol")];
    learn(&mut h, "carol", &roster(1, 1, &moved));
    assert_eq!(h.attribute_device("carol"), "carol-laptop");
    assert_eq!(h.attribute_device("carol-laptop"), "carol-laptop");
    assert!(!h.roster_disputed("carol"));
    let tablet = [
        moved[0].clone(),
        moved[1].clone(),
        own("c2", "carol-tablet"),
    ];
    learn(&mut h, "carol", &roster(1, 2, &tablet));
    assert_eq!(h.attribute_device("carol-tablet"), "carol-laptop");
    learn(&mut h, "carol", &roster(1, 3, &moved[..1]));
    assert_eq!(h.attribute_device("carol-tablet"), "carol-tablet");
    assert_eq!(h.attribute_device("carol"), "carol");
    // An epoch from before is still a rollback.
    let old = roster(1, 2, &tablet);
    assert!(matches!(
        h.apply_resolved("carol", &old.0, &old.1),
        Err(PinRefused::Rollback(_))
    ));
}

/// The same, and the new primary then changed the username (which unlinks the others). Bob,
/// whose pin is from before all of it, goes on seeing one conversation, told or not.
#[test]
fn a_contact_who_moved_the_primary_role_and_was_renamed_stays_one_conversation() {
    for told in [false, true] {
        let mut h = bobs();
        let both = [own("0", "carol"), own("c1", "carol-laptop")];
        learn(&mut h, "carol", &roster(0, 0, &both));
        let caz = no_roster(0, own("0", "carol-laptop"));
        if told {
            h.apply(&InboundEvent::Renamed {
                sender_identity_key: "carol-laptop".into(),
                new_username: "caz".into(),
            });
            assert_eq!(h.names_to_remember(), ["caz"]);
            assert!(h.remember_name("caz", &caz.0));
            assert_eq!(h.pinned_contact_key("caz"), Some("carol"));
        }
        let held = arrives(&mut h, text("carol-laptop", "caz", "one"), &caz);
        assert_eq!(
            held, !told,
            "a name looked up already is not looked up again"
        );
        assert!(!arrives(&mut h, text("carol-laptop", "caz", "two"), &caz));
        assert_eq!(bodies(&h, "carol"), ["one", "two"], "{told}");
        assert_eq!(h.names_to_settle(), Vec::<String>::new());
        if told {
            // She linked another device since: the roster of the new name says so.
            let tablet = [own("0", "carol-laptop"), own("c2", "carol-tablet")];
            learn(&mut h, "caz", &roster(0, 0, &tablet));
            h.apply(&text("carol-tablet", "caz", "three"));
            h.apply(&text("carol-laptop", "caz", "four"));
            assert_eq!(bodies(&h, "carol"), ["one", "two", "three", "four"]);
        }
    }
}

/// Our own account: a device linked, the primary role moved, a device unlinked — seen from
/// the old primary, which signs with the pair it always had.
#[test]
fn our_devices_follow_our_own_roster_through_a_primary_transfer() {
    let mut h = bobs();
    let two = roster(0, 0, &[own("0", "bob"), own("b1", "bob-laptop")]);
    learn(&mut h, "bob", &two);
    h.adopt_self(&two.0);
    assert!(h.is_own_device("bob-laptop"));
    let moved = roster(
        1,
        1,
        &[
            own("0", "bob-laptop"),
            own("b0", "bob"),
            own("b2", "bob-tab"),
        ],
    );
    learn(&mut h, "bob", &moved);
    h.set_self_device("b0", false);
    h.adopt_self(&moved.0);
    for ours in ["bob", "bob-laptop", "bob-tab"] {
        assert!(h.is_own_device(ours), "{ours}");
    }
    learn(&mut h, "max", &mispaired_on("bob-laptop"));
    assert!(!h.is_own_device("max-phone"));
    let fewer = roster(1, 2, &[own("0", "bob-laptop"), own("b0", "bob")]);
    learn(&mut h, "bob", &fewer);
    assert!(!h.is_own_device("bob-tab"));
    assert!(h.is_own_device("bob-laptop"));
    // At the next unlock the linked device knows the account's pair from the roster it is in.
    let mut h = reopened(&h, true);
    h.know_this_device("bob", "bob/sig");
    assert!(h.is_own_device("bob-laptop"));
    assert!(!h.is_own_device("max-phone"));
}

/// The same seen from the old primary while another roster with our key is pinned here (the name
/// we had before): the new primary's devices are ours at once.
#[test]
fn a_primary_transfer_is_not_held_back_by_an_old_roster_on_our_key() {
    for other in [
        roster(0, 0, &[own("0", "bob")]),
        roster(
            0,
            0,
            &[mispaired("0", "bob"), mispaired("m1", "bob-laptop")],
        ),
    ] {
        let mut h = bobs();
        learn(&mut h, "another-name", &other);
        let both = [own("0", "bob"), own("b1", "bob-laptop")];
        learn(&mut h, "bob", &roster(0, 0, &both));
        let moved = roster(1, 1, &[own("0", "bob-laptop"), own("b0", "bob")]);
        learn(&mut h, "bob", &moved);
        h.adopt_self(&moved.0);
        assert!(h.is_own_device("bob-laptop"));
        assert!(h.is_own_device("bob"));
    }
}

/// A contact found under two names (the change was missed), whose laptop is linked under the
/// new one: until the old name was looked up, everything of the laptop's waits — a second
/// message as well as the first — and nothing is dropped.
#[test]
fn what_a_disputed_device_of_a_contacts_sends_waits() {
    let mut h = bobs();
    h.pin_contact("caz", "carol", false);
    let caz = roster(0, 0, &[own("0", "carol"), own("c1", "carol-laptop")]);
    learn(&mut h, "caz", &caz);
    for _ in 0..2 {
        assert_eq!(
            h.device_resolution_candidate("carol-laptop", "caz"),
            Some("caz".into())
        );
    }
    assert!(h.device_unsettled("caz", "carol-laptop"));
    assert!(!h.device_unsettled("caz", "zoe"));
    // Asked for, and not answered: it may be asked for again at once.
    assert_eq!(h.names_to_settle(), ["carol"]);
    h.ask_again(&["carol".into()]);
    assert_eq!(h.names_to_settle(), ["carol"]);
    learn(&mut h, "carol", &no_roster(1, own("0", "carol")));
    assert!(!h.device_unsettled("caz", "carol-laptop"));
    assert_eq!(h.device_resolution_candidate("carol-laptop", "caz"), None);
    assert_eq!(h.attribute_device("carol-laptop"), "carol");
}

/// More names to settle than are asked for at once: the rest are next.
#[test]
fn names_not_asked_for_yet_are_asked_for_next() {
    let mut h = bobs();
    for n in 0..12 {
        let (key, laptop) = (format!("k{n}"), format!("l{n}"));
        h.pin_contact(&format!("old{n:02}"), &key, false);
        let new = roster(0, 0, &[own("0", &key), own("c1", &laptop)]);
        learn(&mut h, &format!("new{n}"), &new);
    }
    let (first, then) = (h.names_to_settle(), h.names_to_settle());
    assert_eq!((first.len(), then.len()), (8, 4));
    assert!(first.iter().all(|name| !then.contains(name)));
}

/// A history that has no key pairs opens with every pin and every device
/// that goes with its account.
#[test]
fn an_older_history_opens_with_its_rosters_and_devices() {
    let mut h = bobs();
    h.pin_contact("dave", "dave", false);
    learn(
        &mut h,
        "carol",
        &roster(0, 0, &[own("0", "carol"), own("c1", "carol-laptop")]),
    );
    // Pinned before signing keys were kept at all.
    let unsigned = [device("0", "dave", ""), device("d1", "dave-laptop", "")];
    learn(&mut h, "dave", &roster(0, 0, &unsigned));
    learn(
        &mut h,
        "bob",
        &roster(0, 0, &[own("0", "bob"), own("b1", "bob-laptop")]),
    );
    learn(&mut h, "max", &mispaired_on("bob"));
    h.device_owner.insert("max-phone".into(), "bob".into());
    let mut h = reopened(&h, true);
    h.know_this_device("bob", "bob/sig");
    assert_eq!(h.attribute_device("carol-laptop"), "carol");
    assert_eq!(h.attribute_device("dave-laptop"), "dave");
    assert!(h.is_own_device("bob-laptop"));
    assert!(!h.is_own_device("max-phone"));
    assert_eq!(h.names_to_settle(), Vec::<String>::new());
    // The next resolve fills in what was not kept.
    let signed = roster(0, 0, &[own("0", "dave"), own("d1", "dave-laptop")]);
    learn(&mut h, "dave", &signed);
    assert_eq!(h.attribute_device("dave-laptop"), "dave");
}

/// The new fields take no room while empty. A device being linked is given the key pairs of
/// the names known here, and nothing else of them.
#[test]
fn a_linked_device_is_given_the_key_pairs_and_an_empty_history_is_as_before() {
    let mut h = bobs();
    learn(&mut h, "carol", &no_roster(0, own("0", "carol")));
    h.apply(&text("carol", "carol", "hi"));
    let out: serde_json::Value = serde_json::from_slice(&h.export_plaintext()).unwrap();
    let kept = serde_json::to_value(&h).unwrap();
    let fresh = serde_json::to_value(History::new()).unwrap();
    for field in ["bound_keys", "introduced", "self_signing_key"] {
        assert!(kept.get(field).is_some(), "{field}");
        assert_eq!(out.get(field).is_some(), field == "bound_keys", "{field}");
        assert!(fresh.get(field).is_none(), "{field}");
    }
    let mut linked = History::new();
    linked.merge_from(&History::import_plaintext(&h.export_plaintext()).unwrap());
    let (found, update) = mispaired_on("carol");
    assert!(linked.apply_resolved("carol", &found, &update).is_err());
}

/// Our primary role moved to our laptop, and the group's list still has the key of the phone
/// that had it before: seen from our devices, it is still the member (its calls are checked by
/// this), and so is the new primary, whose calls are ours too.
#[test]
fn the_phone_that_was_our_primary_is_still_the_member_the_group_lists() {
    let mut h = bobs();
    group(&mut h, "g", &[("bob", "bob"), ("carol", "carol")]);
    let two = roster(0, 0, &[own("0", "bob"), own("b1", "bob-laptop")]);
    learn(&mut h, "bob", &two);
    h.adopt_self(&two.0);
    let speaks = |h: &History, device: &str| {
        let member = h.member_speaking(h.group("g").unwrap(), device);
        member.map(|m| m.username.clone())
    };
    assert_eq!(speaks(&h, "bob"), Some("bob".into()));
    assert_eq!(speaks(&h, "bob-laptop"), Some("bob".into()));
    let moved = roster(1, 1, &[own("0", "bob-laptop"), own("b0", "bob")]);
    learn(&mut h, "bob", &moved);
    h.set_self_device("b0", false);
    h.adopt_self(&moved.0);
    assert_eq!(speaks(&h, "bob"), Some("bob".into()));
    assert_eq!(speaks(&h, "bob-laptop"), Some("bob".into()));
}

/// A contact who told us of a new username and then linked a laptop, in a group that lists the
/// old one and that we only read (so nobody looked the old name up): the key's holder goes by
/// the name whose roster lists the laptop, and that is enough. Nobody else's name is.
#[test]
fn a_renamed_contacts_laptop_speaks_in_a_group_that_lists_the_old_name() {
    let mut h = bobs();
    group(&mut h, "g", &[("bob", "bob"), ("carol", "carol")]);
    h.apply(&InboundEvent::Renamed {
        sender_identity_key: "carol".into(),
        new_username: "caz".into(),
    });
    let caz = roster(0, 0, &[own("0", "carol"), own("c1", "carol-laptop")]);
    learn(&mut h, "caz", &caz);
    learn(&mut h, "max", &mispaired_on("carol"));
    assert_eq!(h.group_sender("g", "carol-laptop"), "carol");
    assert_eq!(h.group_sender("g", "max-phone"), "max-phone");
}

/// The other way round: the group has the new name, which was looked up, and carol's last word
/// to us is the old one. What is known under the name the group lists counts before the word.
#[test]
fn a_members_former_name_does_not_speak_against_the_one_the_group_lists() {
    let mut h = bobs();
    h.apply(&text("carol", "carol", "hi"));
    group(&mut h, "g", &[("bob", "bob"), ("caz", "carol")]);
    learn(&mut h, "caz", &no_roster(0, own("0", "carol")));
    learn(&mut h, "carol", &mispaired_on("carol"));
    assert_eq!(h.group_sender("g", "max-phone"), "max-phone");
    assert_eq!(h.group_sender("g", "carol"), "carol");
}

/// A contact goes by another name now: it is looked up, and the contact filed under it if it is
/// bound to the contact's key. The pair is kept.
#[test]
fn a_contacts_new_name_is_looked_up_and_its_pair_kept() {
    let mut h = bobs();
    learn(&mut h, "carol", &no_roster(0, own("0", "carol")));
    h.apply(&text("dave", "dave", "a stranger's name is not asked for"));
    assert_eq!(h.names_to_remember(), Vec::<String>::new());
    h.apply(&InboundEvent::Renamed {
        sender_identity_key: "carol".into(),
        new_username: "caz".into(),
    });
    assert_eq!(h.names_to_settle(), Vec::<String>::new());
    assert_eq!(h.names_to_remember(), ["caz"]);
    // Only the pair is kept, and only if the name is bound to the contact's key.
    h.remember_name("caz", &no_roster(0, own("0", "zoe")).0);
    let mut h = reopened(&h, false);
    assert_eq!(h.names_to_remember(), ["caz"]);
    let linked = [own("0", "carol"), own("c1", "carol-laptop")];
    h.remember_name("caz", &roster(0, 0, &linked).0);
    assert!(h.pinned_roster("caz").is_none());
    let mut h = reopened(&h, false);
    assert_eq!(h.names_to_remember(), Vec::<String>::new());
    // Another pair for that key is refused from then on.
    let (found, update) = mispaired_on("carol");
    assert!(h.apply_resolved("caz", &found, &update).is_err());
    h.apply(&text("max-phone", "caz", "x"));
    assert!(bodies(&h, "carol").is_empty());
}

/// Dave, whom bob does not know, writes from his laptop. What bob accepts is dave's account:
/// the thread goes on under it whichever of his devices writes next.
#[test]
fn a_request_from_a_laptop_is_accepted_as_the_accounts() {
    let mut h = bobs();
    h.apply_at(&text("dave-laptop", "dave", "hi"), 2_000);
    assert!(h.is_request_pending("dave-laptop"));
    let daves = roster(0, 0, &[own("0", "dave"), own("d1", "dave-laptop")]);
    learn(&mut h, "dave", &daves);
    let account = h.device_owner("dave-laptop").unwrap().to_string();
    assert_eq!(account, "dave");
    // His phone wrote as well: one request.
    h.apply_at(&text("dave", "dave", "it's me"), 2_100);
    assert_eq!(h.request_count(), 2);
    let row = h.move_request("dave-laptop", &account).unwrap();
    assert_eq!((h.request_count(), row.as_str()), (1, "dave"));
    assert!(h.accept_request(&row));
    assert_eq!(h.pinned_contact_key("dave"), Some("dave"));
    h.apply(&text("dave-laptop", "dave", "thanks"));
    let said = bodies(&h, "dave");
    assert_eq!((said[0].as_str(), said[1].as_str()), ("hi", "it's me"));
    assert_eq!(said.last().map(String::as_str), Some("thanks"));
    assert!(bodies(&h, "dave-laptop").is_empty());

    // One from the account itself stays as it is, and one from a contact's laptop is no
    // request any more: their conversation has it.
    let mut h = bobs();
    h.apply(&text("erin", "erin", "hi"));
    assert_eq!(h.move_request("erin", "erin").as_deref(), Some("erin"));
    h.apply(&text("x-laptop", "xavier", "hi"));
    h.pin_contact("xavier", "x", false);
    assert_eq!(h.move_request("x-laptop", "x"), None);
    assert_eq!(bodies(&h, "x"), ["hi"]);
}

/// An accepted contact writes under another name: it is their message, and the name stays
/// free until it is found to be theirs.
#[test]
fn a_contact_takes_no_second_name_by_writing_under_it() {
    let mut h = bobs();
    learn(&mut h, "carol", &no_roster(0, own("0", "carol")));
    h.apply(&text("carol", "zoe", "hi"));
    assert_eq!(bodies(&h, "carol"), ["hi"]);
    assert_eq!(h.pinned_contact_key("zoe"), None);
    // The zoe there is can still reach bob.
    h.apply(&text("zoes-phone", "zoe", "hello"));
    assert!(h.request_pending_for_key("zoes-phone"));

    assert_eq!(h.names_to_remember(), ["zoe"]);
    assert!(!h.remember_name("zoe", &no_roster(0, own("0", "zoes-phone")).0));
    assert_eq!(h.pinned_contact_key("carol"), Some("carol"));
    // A name that is hers she has, with everything bob set for her. What her new laptop writes
    // under it before it was looked up waits for that: it is no stranger's.
    h.apply(&text("carol", "caz", "it's me"));
    let waits = h.device_resolution_candidate("carol-laptop", "caz");
    assert_eq!(waits.as_deref(), Some("caz"));
    assert_eq!(h.names_to_remember(), ["caz"]);
    assert!(h.remember_name("caz", &no_roster(0, own("0", "carol")).0));
    assert_eq!(h.pinned_contact_key("caz"), Some("carol"));
    assert_eq!(h.pinned_contact_key("carol"), None);
    assert!(h.contact_verified("caz"));
}

/// Somebody whose request still waits changes their username: the request is theirs under the new
/// one, and the old one is free for whoever has it next.
#[test]
fn a_request_follows_its_senders_new_name() {
    let mut h = bobs();
    h.apply(&text("dave", "dave", "hi"));
    h.apply(&InboundEvent::Renamed {
        sender_identity_key: "dave".into(),
        new_username: "davy".into(),
    });
    let (row, pin) = h.pending_requests().remove(0);
    assert_eq!(History::display_name(&row, &pin), "davy");
    assert!(h.accept_request(&row));
    assert_eq!(h.pinned_contact_key("davy"), Some("dave"));
    h.apply(&text("zoe", "dave", "hello"));
    assert!(h.request_pending_for_key("zoe"));
}

/// A contact changed their username without our hearing of it, and moved their account: their old
/// phone, which is who they are here, goes by the new name, whose roster has it.
#[test]
fn a_contacts_old_phone_says_who_they_are_now() {
    let mut h = bobs();
    let caz = roster(1, 1, &[own("0", "carol-laptop"), own("c0", "carol")]);
    learn(&mut h, "caz", &caz);
    h.apply(&text("carol", "caz", "one"));
    assert_eq!(h.names_to_remember(), ["caz"]);
    assert!(h.remember_name("caz", &caz.0));
    assert_eq!(h.pinned_contact_key("caz"), Some("carol"));
    h.apply(&text("carol", "caz", "two"));
    h.apply(&text("carol-laptop", "caz", "three"));
    let said = bodies(&h, "carol");
    assert!(said.contains(&"two".into()) && said.contains(&"three".into()));
}

/// The name a contact had before is not asked about again on account of what a device of theirs
/// said then.
#[test]
fn a_contacts_former_name_is_not_looked_up_again() {
    let mut h = bobs();
    let both = roster(0, 0, &[own("0", "carol"), own("c1", "carol-laptop")]);
    learn(&mut h, "carol", &both);
    h.apply(&text("carol-laptop", "carol", "from the laptop"));
    h.apply(&InboundEvent::Renamed {
        sender_identity_key: "carol".into(),
        new_username: "caz".into(),
    });
    assert_eq!(h.names_to_remember(), ["caz"]);
    assert!(h.remember_name("caz", &no_roster(0, own("0", "carol")).0));
    assert_eq!(h.names_to_remember(), Vec::<String>::new());
}

/// A request from a new laptop of somebody who is a contact under another name: what it says goes
/// below what was said before, and the group it invites to is joined.
#[test]
fn a_request_from_a_contacts_laptop_joins_their_conversation() {
    let mut h = bobs();
    h.apply_at(&text("carol", "carol", "before"), 2_000);
    h.apply_at(&text("carol-laptop", "caz", "after"), 3_000);
    use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine as _};
    let sk = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
    let sign = |p: &[u8]| {
        use ed25519_dalek::Signer;
        STANDARD_NO_PAD.encode(sk.sign(p).to_bytes())
    };
    let member = |name: &str, key: &str| kt_log::GroupMemberEntry {
        username: name.into(),
        identity_key: key.into(),
    };
    let epoch = GroupEpoch::genesis(
        "g".into(),
        vec![member("caz", "carol-laptop"), member("bob", "bob")],
        STANDARD_NO_PAD.encode(sk.verifying_key().as_bytes()),
        "carol-laptop".into(),
        1_000,
        sign,
    );
    h.apply(&InboundEvent::GroupRosterUpdate {
        sender_identity_key: "carol-laptop".into(),
        epoch,
        name: "Walks".into(),
        disappearing_secs: Some(60),
        avatar: None,
        beside: None,
    });
    // Somebody in it changed its name and timer before bob had accepted the invite.
    h.apply(&InboundEvent::GroupRenamed {
        sender_identity_key: "carol-laptop".into(),
        group_id: "g".into(),
        name: "Hikes".into(),
        at: None,
    });
    h.apply(&InboundEvent::GroupTimerUpdate {
        sender_identity_key: "carol-laptop".into(),
        group_id: "g".into(),
        disappearing_secs: Some(3600),
        at: None,
    });
    assert!(h.group("g").is_none());
    assert_eq!(h.move_request("carol-laptop", "carol"), None);
    assert_eq!(bodies(&h, "carol"), ["before", "after"]);
    let g = h.group("g").unwrap();
    assert_eq!(
        (g.name.as_str(), g.disappearing_secs),
        ("Hikes", Some(3600))
    );
}

/// A request keeps the name it came with if the new one is not a stranger's to give.
#[test]
fn a_request_does_not_take_a_contacts_name() {
    let mut h = bobs();
    h.apply(&text("dave", "dave", "hi"));
    for name in ["carol", "", crate::NOTE_TO_SELF_PEER] {
        h.apply(&InboundEvent::Renamed {
            sender_identity_key: "dave".into(),
            new_username: name.into(),
        });
        let (row, pin) = h.pending_requests().remove(0);
        assert_eq!(History::display_name(&row, &pin), "dave");
    }
}

/// A device says it goes by a name now that is bound to its own key. The contact whose roster
/// lists that key gets the name only if the roster has the signing key that goes with it.
#[test]
fn a_devices_new_name_is_the_contacts_only_if_the_device_is() {
    for (signer, theirs) in [("dave/sig", true), ("max/sig", false)] {
        let mut h = bobs();
        h.pin_contact("max", "max", false);
        learn(
            &mut h,
            "max",
            &roster(0, 0, &[own("0", "max"), device("1", "dave", signer)]),
        );
        h.apply(&InboundEvent::Renamed {
            sender_identity_key: "dave".into(),
            new_username: "dan".into(),
        });
        assert_eq!(h.names_to_remember(), ["dan"]);
        let found = no_roster(0, own("0", "dave")).0;
        assert_eq!(h.remember_name("dan", &found), theirs);
        let row = if theirs { "dan" } else { "max" };
        assert_eq!(h.pinned_contact_key(row), Some("max"));
        assert_eq!(h.pinned_contact_key("dan").is_some(), theirs);
        let key = if theirs { "max" } else { "dave" };
        assert_eq!(h.attribute_device("dave"), key);
    }
}
