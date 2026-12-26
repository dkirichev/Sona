//! Members whom what is sent to a group does not reach (`members`).

use super::claims_tests::{bobs, bodies, group, learn, no_roster, own, reopened, roster, text};
use super::*;

fn member(name: &str, key: &str) -> GroupMember {
    GroupMember {
        username: name.into(),
        identity_key: key.into(),
    }
}

fn lines(h: &History) -> Vec<String> {
    let messages = &h.group("g").unwrap().messages;
    messages
        .iter()
        .filter(|m| m.system)
        .map(|m| m.body.clone())
        .collect()
}

#[test]
fn the_thread_says_once_that_a_name_has_a_new_owner() {
    let mut h = bobs();
    let members = [("bob", "bob"), ("carol", "carol"), ("dave", "dave")];
    group(&mut h, "g", &members);
    let carol = member("carol", "carol");
    let gone = [LeftOut::new(&carol, WhyLeftOut::NewOwner)];
    let dave = [member("dave", "dave")];
    assert!(!h.note_left_out("g", &[], &dave, 1), "nothing to say");
    assert!(!h.name_taken("g", "carol"));

    assert!(h.note_left_out("g", &gone, &dave, 2));
    assert!(!h.note_left_out("g", &gone, &dave, 3));
    // Nor after a restart.
    let mut h: History = serde_json::from_value(serde_json::to_value(&h).unwrap()).unwrap();
    assert!(!h.note_left_out("g", &gone, &dave, 4));
    let said = lines(&h);
    assert_eq!(said.len(), 1);
    assert!(
        said[0].contains("“carol” belongs to somebody else now"),
        "{said:?}"
    );
    assert!(said[0].contains("The group's admin can remove"), "{said:?}");
    assert!(h.name_taken("g", "carol") && !h.name_taken("g", "dave"));

    // Another reason is news; so is the same one again, once she was reached in between.
    let refused = [LeftOut::new(&carol, WhyLeftOut::Refused)];
    assert!(h.note_left_out("g", &refused, &dave, 5));
    assert!(!h.name_taken("g", "carol"));
    assert!(!h.note_left_out("g", &[], &[carol], 6));
    assert!(h.note_left_out("g", &gone, &dave, 7));
    assert_eq!(lines(&h).len(), 3);

    // The admin listed her again, under the name and key she has now.
    group(&mut h, "h", &[]);
    let g = h.groups.get_mut("g").unwrap();
    g.members[1] = member("caz", "carol");
    assert!(!h.name_taken("g", "carol"));
    assert!(!h.note_left_out("g", &[], &dave, 8));
    assert!(h.group("g").unwrap().left_out.is_empty());
    // And of somebody the group does not list, it says nothing.
    assert!(!h.note_left_out("g", &gone, &dave, 9));
}

#[test]
fn the_admin_and_who_gave_up_the_name_read_it_as_it_concerns_them() {
    let mut h = bobs();
    group(&mut h, "g", &[("bobby", "bob"), ("carol", "carol")]);
    h.groups.get_mut("g").unwrap().admin = Some(GroupAdmin {
        epoch_seq: 0,
        admin_key: "bob/sig".into(),
        admin_identity_key: "bob".into(),
        creator_admin_key: None,
    });
    let of = |name: &str, key: &str| LeftOut::new(&member(name, key), WhyLeftOut::NewOwner);
    h.note_left_out("g", &[of("carol", "carol"), of("bobby", "bob")], &[], 1);
    let said = lines(&h);
    assert!(said[0].contains("You can remove “carol”"), "{said:?}");
    assert!(said[1].contains("lists you as “bobby”"), "{said:?}");
}

/// Only a member whose name was seen to lead to another key is worth asking about.
#[test]
fn members_whose_name_leads_elsewhere_are_found_in_what_was_resolved() {
    let mut h = bobs();
    let members = [("bob", "bob"), ("carol", "carol"), ("dave", "dave")];
    group(&mut h, "g", &members);
    assert_eq!(h.parted_members("g"), []);
    learn(&mut h, "carol", &no_roster(0, own("0", "carol")));
    assert_eq!(h.parted_members("g"), []);
    learn(&mut h, "dave", &no_roster(2, own("0", "zoe")));
    let dave = (Listed::only(&member("dave", "dave")), "zoe".to_string());
    assert_eq!(h.parted_members("g"), [dave]);
    assert_eq!(h.parted_members("no group"), []);
}

/// Carol's account moves to her laptop, and its key with it; the phone stays linked, or not.
/// The change is hers (the phone signed it): what she writes goes on in her conversation, also
/// before bob has accepted the new key, and after that the conversation is all there.
#[test]
fn a_contact_who_moved_their_account_is_the_contact_they_were() {
    let laptop = own("0", "carol-laptop");
    let both = [laptop.clone(), own("c0", "carol")];
    for moved in [roster(1, 1, &both), no_roster(1, laptop.clone())] {
        let mut h = bobs();
        learn(&mut h, "carol", &no_roster(0, own("0", "carol")));
        h.apply(&text("carol", "carol", "from the phone"));
        assert_eq!(h.parted_contact("carol"), None);
        learn(&mut h, "carol", &moved);
        let change = h.parted_contact("carol").unwrap();
        assert_eq!((&*change.from, &*change.to), ("carol", "carol-laptop"));
        assert_eq!(change.signer.as_deref(), Some("carol/sig"));
        assert!(change.bound);
        // Asked about for a device of that account.
        assert_eq!(h.key_to_ask_about("zoe", "carol"), None);
        let ask = h.key_to_ask_about("carol-laptop", "carol");
        assert_eq!(ask.as_deref(), Some("carol"));

        h.note_handed_on("carol", "carol-laptop");
        let mut h = reopened(&h, false);
        assert_eq!(h.parted_contact("carol"), None);
        h.apply(&text("carol-laptop", "carol", "from the laptop"));
        h.apply(&text("carol", "carol", "from the phone again"));
        let all = ["from the phone", "from the laptop", "from the phone again"];
        assert_eq!(bodies(&h, "carol"), all);
        assert!(h.contact_verified("carol"));
        assert_eq!(
            h.pinned_contact_key("carol"),
            Some("carol"),
            "not accepted yet"
        );

        h.pin_contact("carol", "carol-laptop", false);
        h.carry_conversation("carol", "carol-laptop");
        h.apply(&text("carol-laptop", "carol", "still me"));
        assert_eq!(bodies(&h, "carol-laptop").len(), 4);
        assert!(bodies(&h, "carol").is_empty());
    }
}

/// A key that changed otherwise is another person's until the user says so: nothing of theirs is
/// in the contact's conversation, and it is not carried over to them.
#[test]
fn a_key_nobody_handed_on_is_somebody_elses() {
    let mut h = bobs();
    learn(&mut h, "carol", &no_roster(0, own("0", "carol")));
    h.apply(&text("carol", "carol", "hi"));
    learn(&mut h, "carol", &no_roster(2, own("0", "zoe")));
    h.apply(&text("zoe", "carol", "i have this name now"));
    assert_eq!(bodies(&h, "carol"), ["hi"]);
    h.pin_contact("carol", "zoe", false);
    h.carry_conversation("carol", "zoe");
    assert!(bodies(&h, "zoe").is_empty());
}

/// Dave's account moved since the group was made, whose list has the key of his phone: what his
/// other devices write there is his, once a look found that the change was his.
#[test]
fn a_member_who_moved_their_account_is_the_member_the_group_lists() {
    let both = [own("0", "dave-laptop"), own("d0", "dave")];
    let moved = roster(1, 1, &both);
    for his in [true, false] {
        let mut h = bobs();
        group(&mut h, "g", &[("bob", "bob"), ("dave", "dave")]);
        h.apply(&InboundEvent::GroupMessage {
            sender_identity_key: "dave-laptop".into(),
            group_id: "g".into(),
            msg_id: "one".into(),
            body: "one".into(),
            sent_at: 1_000,
            expire_secs: None,
            reply: None,
            forwarded: false,
            after: None,
            epoch: None,
            sticker: None,
        });
        let look = h.next_look().unwrap();
        let found = [("dave".to_string(), moved.clone())];
        let asked = h.changed_keys(&look, &found);
        assert_eq!(asked.len(), 1);
        assert_eq!((&*asked[0].from, &*asked[0].to), ("dave", "dave-laptop"));
        if his {
            h.note_handed_on("dave", "dave-laptop");
        }
        h.conclude_look(&look, Some(&found), unix_now());
        let shown = &h.group("g").unwrap().messages;
        let senders: Vec<_> = shown.iter().map(|m| m.sender.as_deref()).collect();
        let expected: &[_] = if his { &[Some("dave")] } else { &[] };
        assert_eq!(senders, expected);
        assert_eq!(h.group_sender("g", "dave"), "dave", "his phone, as ever");
    }
}

/// A look at a group takes nothing from a contact whose key changed otherwise: that waits for
/// the user.
#[test]
fn a_look_leaves_a_contacts_changed_key_to_the_user() {
    let mut h = bobs();
    group(&mut h, "g", &[("bob", "bob"), ("carol", "carol")]);
    learn(&mut h, "carol", &no_roster(0, own("0", "carol")));
    h.apply(&InboundEvent::GroupMemberLeft {
        sender_identity_key: "zoe-laptop".into(),
        group_id: "g".into(),
        epoch: None,
    });
    let look = h.next_look().unwrap();
    let zoes = roster(2, 0, &[own("0", "zoe"), own("z1", "zoe-laptop")]);
    h.conclude_look(&look, Some(&[("carol".to_string(), zoes)]), unix_now());
    assert!(h.pinned_roster("carol").is_none());
    assert_eq!(h.group("g").unwrap().members.len(), 2);
}

/// The same, under a name dave took before that, as he told bob: the group lists the old one.
#[test]
fn a_renamed_member_who_moved_their_account_is_still_that_member() {
    let mut h = bobs();
    group(&mut h, "g", &[("bob", "bob"), ("dave", "dave")]);
    h.apply(&text("dave", "davy", "hi"));
    h.apply(&InboundEvent::GroupMemberLeft {
        sender_identity_key: "davys-tablet".into(),
        group_id: "g".into(),
        epoch: None,
    });
    let look = h.next_look().unwrap();
    let moved = roster(1, 1, &[own("0", "dave-laptop"), own("d2", "davys-tablet")]);
    let found = [
        ("dave".to_string(), no_roster(1, own("0", "dave"))),
        ("davy".to_string(), moved),
    ];
    let asked = h.changed_keys(&look, &found);
    assert_eq!((&*asked[0].username, &*asked[0].from), ("davy", "dave"));
    h.note_handed_on("dave", "dave-laptop");
    assert_eq!(h.conclude_look(&look, Some(&found), unix_now()).len(), 1);
    assert_eq!(h.group("g").unwrap().members.len(), 1);
}

/// Carol told bob that she goes by another name now, from the laptop her account moved to: whom a group means by the new name and the phone's key is known here.
#[test]
fn a_contact_who_moved_and_was_renamed_is_known_in_a_group() {
    let mut h = bobs();
    let both = [own("0", "carol"), own("c1", "carol-laptop")];
    learn(&mut h, "carol", &roster(0, 0, &both));
    group(&mut h, "g", &[("bob", "bob"), ("caz", "carol")]);
    h.apply(&InboundEvent::Renamed {
        sender_identity_key: "carol-laptop".into(),
        new_username: "caz".into(),
    });
    // (bob himself is none of those he writes to.)
    assert_eq!(h.members_listed("g").len(), 1);
    assert_eq!(h.members_listed("g")[0].now, None);
    assert!(h.remember_name("caz", &no_roster(0, own("0", "carol-laptop")).0));
    let now = h.members_listed("g")[0].now.clone();
    assert_eq!(now.as_deref(), Some("carol-laptop"));
    assert!(h.parted_members("g").is_empty());
}

/// Carol moved, and bob has accepted that on his laptop only. What he writes from there names
/// her by the new key, and it is the same conversation here; when he accepts it here as well,
/// everything is in the order it came.
#[test]
fn our_other_device_names_the_same_conversation_by_another_key() {
    let mut h = bobs();
    let ours = roster(0, 0, &[own("0", "bob"), own("b1", "bob-laptop")]);
    learn(&mut h, "bob", &ours);
    h.adopt_self(&ours.0);
    learn(&mut h, "carol", &no_roster(0, own("0", "carol")));
    h.apply_at(&text("carol", "carol", "one"), 2_000);
    let mine = |peer: &str, id: &str| InboundEvent::SelfSentText {
        sender_identity_key: "bob-laptop".into(),
        peer_key: peer.into(),
        peer_username: "carol".into(),
        msg_id: id.into(),
        body: id.into(),
        sent_at: 1_000,
        reply: None,
        expire_secs: None,
        forwarded: false,
        after: None,
        sticker: None,
    };
    // Before anybody here knew that the new key is hers too.
    h.apply_at(&mine("carol-laptop", "two"), 2_100);
    learn(&mut h, "carol", &no_roster(1, own("0", "carol-laptop")));
    h.note_handed_on("carol", "carol-laptop");
    h.apply_at(&text("carol-laptop", "carol", "three"), 2_200);
    h.apply_at(&mine("carol-laptop", "four"), 2_300);
    assert_eq!(bodies(&h, "carol"), ["one", "three", "four"]);

    h.pin_contact("carol", "carol-laptop", false);
    h.carry_conversation("carol", "carol-laptop");
    let all = ["one", "two", "three", "four"];
    assert_eq!(bodies(&h, "carol-laptop"), all);
    // The other way round: that device still knows her by the old key.
    h.apply_at(&mine("carol", "five"), 2_400);
    assert_eq!(bodies(&h, "carol-laptop").len(), 5);
}

/// Until it is known whether a contact handed their key on, everything they send waits; the
/// answer "no" stands for a while.
#[test]
fn everything_waits_while_a_changed_key_is_in_question() {
    let mut h = bobs();
    learn(&mut h, "carol", &no_roster(0, own("0", "carol")));
    learn(&mut h, "carol", &no_roster(1, own("0", "carol-laptop")));
    for _ in 0..3 {
        let asked = h.key_to_ask_about("carol-laptop", "carol");
        assert_eq!(asked.as_deref(), Some("carol"));
    }
    let change = h.parted_contact("carol").unwrap();
    h.note_not_handed_on(&change);
    assert_eq!(h.key_to_ask_about("carol-laptop", "carol"), None);
}

/// Accepted under the key their account has now, a contact is owed what they were owed, told of
/// what they had yet to be told; and what was deleted stays deleted.
#[test]
fn what_is_still_to_be_done_in_a_conversation_goes_along_with_it() {
    let laptop = own("0", "carol-laptop");
    let mut h = bobs();
    learn(&mut h, "carol", &no_roster(0, own("0", "carol")));
    h.apply(&text("carol", "carol", "gone soon"));
    let id = h.messages("carol")[0].msg_id.clone();
    h.remember_gone("carol", &id, true, false, unix_now());
    h.delete_message("carol", &id);
    let to = ("tablet-box".to_string(), "carol-tablet".to_string());
    h.queue_change(PendingChange {
        id: "1".into(),
        convo: "carol".into(),
        username: "carol".into(),
        change: Change::edit("m", "new"),
        sealed_for: Vec::new(),
        without: vec![to.clone()],
        aside: Some(unix_now()),
    });
    h.owe(vec![Owed {
        msg_id: "m".into(),
        convo: "carol".into(),
        group: false,
        mailbox: to.0,
        key: to.1,
        ours: false,
        since: unix_now(),
    }]);
    h.apply(&text("carol", "carol", "stays"));
    learn(&mut h, "carol", &no_roster(1, laptop));
    h.note_handed_on("carol", "carol-laptop");
    h.pin_contact("carol", "carol-laptop", false);
    h.carry_conversation("carol", "carol-laptop");

    assert_eq!(h.owed_in("carol-laptop").len(), 1);
    assert_eq!(h.pending_changes()[0].convo, "carol-laptop");
    let late = InboundEvent::Message {
        sender_identity_key: "carol-laptop".into(),
        sender_username: "carol".into(),
        msg_id: id,
        body: "gone soon".into(),
        sent_at: 1,
        reply: None,
        expire_secs: None,
        forwarded: false,
        sticker: None,
    };
    h.apply(&late);
    assert_eq!(bodies(&h, "carol-laptop"), ["stays"]);
}
