//! What a device never does with its own account's roster: seal anything to itself. And what
//! a member's device is owed while nothing is known of the member.

use super::*;
use crate::history::{GroupRecord, Owed, OwnNews, RosterDevice, WhyLeftOut};
use crate::{Group, GroupMember};

fn account(name: &str) -> Account {
    crypto_core::create_account_with_username(name, "Test-Password-123!")
        .unwrap()
        .0
}

fn key(account: &Account) -> String {
    account.ratchet_ref().identity_key()
}

fn device(id: &str, key: &str) -> RosterDevice {
    RosterDevice {
        device_id: id.into(),
        identity_key: key.into(),
        signing_key: String::new(),
    }
}

/// Maya's laptop, linked to her phone, with a session to each member's devices — and one with
/// itself, as an account that once opened one still has.
struct Laptop {
    client: Client,
    account: Account,
    history: History,
    group: Group,
    roster: Vec<RosterDevice>,
    bob: String,
}

fn laptop() -> Laptop {
    let (mut phone, mut me, mut bob) = (account("maya"), account("maya"), account("bob"));
    for bundle in [
        phone.ratchet().create_bundle(),
        bob.ratchet().create_bundle(),
        me.ratchet().create_bundle(),
    ] {
        me.ratchet().establish_outbound(&bundle).unwrap();
    }
    let roster = vec![device("0", &key(&phone)), device("ab", &key(&me))];
    let mut history = History::new();
    history.set_self_device("ab", false);
    history.set_self_primary_key(&key(&phone));
    history
        .pin_roster("maya", 0, 1, &key(&phone), roster.clone())
        .unwrap();
    let member = |name: &str, key: String| GroupMember {
        username: name.into(),
        identity_key: key,
    };
    Laptop {
        client: Client::new("http://127.0.0.1:9", "ws://127.0.0.1:9/v1/ws", ""),
        history,
        group: Group {
            id: "g".into(),
            name: "g".into(),
            members: vec![member("maya", key(&phone)), member("bob", key(&bob))],
        },
        roster,
        bob: IdentityHash::from_identifier("bob").as_str().to_string(),
        account: me,
    }
}

/// Typing in a group on a linked device is told to the other members, not to our own devices —
/// this one, least of all, could not open it.
#[test]
fn typing_in_a_group_is_told_to_the_others_only() {
    let mut l = laptop();
    let told = l
        .client
        .prepare_group_typing_fanout(&mut l.account, &l.history, &l.group, true)
        .unwrap();
    let to: Vec<_> = told.iter().map(|e| e.to.as_str().to_string()).collect();
    assert_eq!(to, [l.bob]);
}

/// Nor is a session with this very device ever opened.
#[test]
fn a_device_needs_no_session_with_itself() {
    let l = laptop();
    let fresh = account("maya");
    let mut roster = l.roster.clone();
    roster[1].identity_key = key(&fresh);
    let resolved = ResolvedDevices {
        primary_key: roster[0].identity_key.clone(),
        roster_seq: Some(1),
        devices: roster,
        proven: Vec::new(),
    };
    let missing = l.client.missing_device_sessions(&fresh, "maya", &resolved);
    let missing: Vec<_> = missing.iter().map(|d| d.device_id.as_str()).collect();
    assert_eq!(missing, ["0"]);
}

/// Bob's tablet is owed a message to the group. While nothing can be learnt of his name it stays
/// owed: the devices named without him are not all there are. Once the name is known to be
/// somebody else's it is not; and when he can be asked about again, the tablet gets it.
#[test]
fn a_member_nobody_can_say_anything_of_just_now_stays_owed() {
    use WhyLeftOut::{NewOwner, NotTheirs, Refused, Unknown};
    let resolved = |of: &[RosterDevice]| {
        let primary = of[0].identity_key.clone();
        let devices = ResolvedDevices {
            primary_key: primary.clone(),
            roster_seq: Some(1),
            devices: of.to_vec(),
            proven: Vec::new(),
        };
        let update = RosterUpdate::Verified {
            binding_seq: 0,
            seq: 1,
            primary_key: primary,
            devices: of.to_vec(),
        };
        (devices, update)
    };
    for (left_out, still_owed) in [
        (Some(Unknown), true),
        (Some(Refused), true),
        (Some(NewOwner), false),
        (Some(NotTheirs), false),
        (None, false),
    ] {
        let mut l = laptop();
        let bob = l.group.members[1].clone();
        let mut tablet = account("bob");
        let bundle = tablet.ratchet().create_bundle();
        l.account.ratchet().establish_outbound(&bundle).unwrap();
        let bobs = [device("0", &bob.identity_key), device("cd", &key(&tablet))];
        let mailbox = l.client.device_mailbox_from_hash(&l.bob, "cd").unwrap();
        let group = GroupRecord {
            name: "g".into(),
            members: l.group.members.clone(),
            ..Default::default()
        };
        let mut all = serde_json::to_value(&l.history).unwrap();
        all["groups"] = serde_json::json!({ "g": group });
        l.history = serde_json::from_value(all).unwrap();
        l.history
            .record_group_message("g", "me", "m1", "hello", 100, None, None);
        assert!(l.history.group_message("g", "m1").is_some());
        l.history.owe(vec![Owed {
            msg_id: "m1".into(),
            convo: "g".into(),
            group: true,
            mailbox: mailbox.clone(),
            key: key(&tablet),
            ours: false,
            since: now(),
        }]);
        let mut routes = FanRoutes::of_group("maya", resolved(&l.roster), false);
        match left_out {
            Some(why) => routes.leave_out(&bob, why),
            None => routes.add_member(&bob, resolved(&bobs), false),
        }
        l.client
            .seal_owed(&routes, &mut l.account, &mut l.history, "g", "", |m| m)
            .unwrap();
        assert_eq!(l.history.owes(&key(&tablet)), still_owed, "{left_out:?}");
        let sealed = l.history.outbox_for(&mailbox).len();
        assert_eq!(sealed, usize::from(left_out.is_none()), "{left_out:?}");
    }
}

/// Bob's account as `history` has it: his primary, and a linked device.
fn pin_bob(l: &mut Laptop, primary: &str, linked: &str) {
    let devices = vec![device("0", primary), device("cd", linked)];
    l.history.pin_roster("bob", 0, 1, primary, devices).unwrap();
}

/// The contact for a device is at the mailbox that device reads; for a key nothing is known of,
/// at the account's.
#[test]
fn a_contact_for_a_device_is_at_its_own_mailbox() {
    let mut l = laptop();
    let tablet = l.client.device_mailbox("bob", "cd").unwrap();
    let to = |l: &Laptop, key: &str| l.history.device_contact("bob", key).identity_hash;
    assert_eq!(to(&l, "tablet"), l.bob, "no roster");
    pin_bob(&mut l, "phone", "tablet");
    assert_eq!(to(&l, "tablet"), tablet);
    assert_eq!(to(&l, "phone"), l.bob, "the primary reads the account's");
    assert_eq!(to(&l, "another"), l.bob, "in no roster");
    let contact = l.history.device_contact("bob", "tablet");
    assert_eq!(contact.username, "bob");
    assert_eq!(contact.identity_key, "tablet");
}

/// Bob moved his account to a new phone, and the user has not accepted the new key yet: the
/// conversation is with the old phone, a linked device now. An edit goes to it, where it reads.
#[test]
fn a_change_goes_to_the_device_the_conversation_is_with() {
    let mut l = laptop();
    let old_phone = l.group.members[1].identity_key.clone();
    pin_bob(&mut l, "new phone", &old_phone);
    let contact = crate::contact_for("bob", &old_phone);
    let edit = crate::history::Change::edit("m1", "in other words");
    l.client
        .say_change(&mut l.account, &mut l.history, &contact, edit, false)
        .unwrap();
    let mailbox = l.client.device_mailbox("bob", "cd").unwrap();
    assert_eq!(l.history.outbox_for(&mailbox).len(), 1);
    assert_eq!(l.history.outbox_for(&l.bob).len(), 0, "not at the new one");
}

fn resolved(of: &[RosterDevice]) -> (ResolvedDevices, RosterUpdate) {
    let primary = of[0].identity_key.clone();
    let devices = ResolvedDevices {
        primary_key: primary.clone(),
        roster_seq: Some(1),
        devices: of.to_vec(),
        proven: Vec::new(),
    };
    let update = RosterUpdate::Verified {
        binding_seq: 0,
        seq: 1,
        primary_key: primary,
        devices: of.to_vec(),
    };
    (devices, update)
}

/// Maya's laptop with a tablet beside her phone, and the phone's own account to read what comes.
fn three() -> (Laptop, Account, [String; 2]) {
    let mut l = laptop();
    let (mut phone, mut tablet) = (account("maya"), account("maya"));
    for a in [&mut phone, &mut tablet] {
        let bundle = a.ratchet().create_bundle();
        l.account.ratchet().establish_outbound(&bundle).unwrap();
    }
    l.roster[0] = device("0", &key(&phone));
    l.roster.push(device("cd", &key(&tablet)));
    l.history = History::new();
    l.history.set_self_device("ab", false);
    l.history.set_self_primary_key(&key(&phone));
    let pinned = l
        .history
        .pin_roster("maya", 0, 1, &key(&phone), l.roster.clone());
    pinned.unwrap();
    let at = [
        IdentityHash::from_identifier("maya").as_str().to_string(),
        l.client.device_mailbox("maya", "cd").unwrap(),
    ];
    (l, phone, at)
}

fn read(account: &mut Account, sealed: Vec<Envelope>) -> Vec<crate::InboundEvent> {
    let opened = sealed.iter().map(|e| {
        let frame = serde_json::json!({ "type": "message", "envelope": e }).to_string();
        match crate::decode_frame(&frame, account) {
            crate::Decoded::Event { event, .. } => event,
            other => panic!("{other:?}"),
        }
    });
    opened.collect()
}

/// A device that asks is answered, and nobody else is. What is set goes in as many messages as it
/// takes for each to be let through, and every bit of it is in one of them.
#[test]
fn who_asks_is_told_all_that_is_set_in_parts() {
    let (mut l, mut phone, [to_phone, to_tablet]) = three();
    let name = "n".repeat(500);
    for i in 0..100 {
        let (user, their) = (format!("u{i}"), format!("k{i}"));
        l.history.auto_pin_contact(&user, &their);
        let named = |c: &mut crate::history::ContactPin| c.nickname = Some(name.clone());
        assert!(l.history.set_for_contact(&user, named));
    }
    l.history.keep_note_news(Vec::new());
    l.history.apply(&crate::InboundEvent::SelfNews {
        sender_identity_key: key(&phone),
        news: OwnNews {
            ask: true,
            ..Default::default()
        },
    });
    let mut routes = FanRoutes::of_group("maya", resolved(&l.roster), false);
    routes.leave_out(&l.group.members[1], WhyLeftOut::Unknown);
    l.client
        .seal_notes(&routes, &mut l.account, &mut l.history, |m| m)
        .unwrap();
    assert_eq!(l.history.outbox_for(&to_tablet).len(), 0);
    let sealed = l.history.outbox_for(&to_phone);
    assert!(sealed.len() > 2, "{}", sealed.len());
    let mut there = History::new();
    there.set_self_device("0", true);
    there.set_self_primary_key(&key(&phone));
    let pinned = there.pin_roster("maya", 0, 1, &key(&phone), l.roster.clone());
    pinned.unwrap();
    for i in 0..100 {
        there.auto_pin_contact(&format!("u{i}"), &format!("k{i}"));
    }
    for event in read(&mut phone, sealed) {
        there.apply(&event);
    }
    let mut names = there.contact_pins().map(|(_, p)| p.nickname.as_ref());
    assert!(names.all(|n| n == Some(&name)));
}

/// Our own copies wait any time up to a second, another one each time; and the outbox, which counts
/// in whole seconds, sends none of them before that.
#[test]
fn our_own_copies_wait_a_second_at_the_most() {
    let waits: Vec<u128> = (0..200).map(|_| self_sync_delay().as_millis()).collect();
    assert!(waits.iter().all(|ms| *ms <= 1_000));
    let (least, most) = (waits.iter().min().unwrap(), waits.iter().max().unwrap());
    assert!(*least < 200 && *most > 800, "{least}..{most}");
    const { assert!((SELF_SYNC_DUE_SECS - 1) * 1_000 >= SELF_SYNC_MAX_DELAY_MS) };
}

/// The primary unlinks the tablet. The laptop hears of it before anything else, without a look at
/// the list: what the tablet says from then on is a stranger's, and a list from before it does not
/// bring it back. Nobody but the primary can say so.
#[test]
fn the_others_hear_at_once_that_a_device_was_unlinked() {
    let (mut phone, mut laptop, tablet) = (account("maya"), account("maya"), account("maya"));
    let bundle = laptop.ratchet().create_bundle();
    phone.ratchet().establish_outbound(&bundle).unwrap();
    let list = vec![
        device("0", &key(&phone)),
        device("ab", &key(&laptop)),
        device("cd", &key(&tablet)),
    ];
    let knows = |id: &str| {
        let mut h = History::new();
        h.set_self_device(id, id == "0");
        h.set_self_primary_key(&key(&phone));
        h.pin_roster("maya", 0, 0, &key(&phone), list.clone())
            .unwrap();
        h.pin_contact("bob", "bob-key", false);
        h
    };
    let (mut here, mut there) = (knows("0"), knows("ab"));
    here.tell_of_note("n");
    here.pin_roster("maya", 0, 1, &key(&phone), list[..2].to_vec())
        .unwrap();
    here.tell_of_unlinked(1, vec![key(&tablet)]);
    let client = Client::new("http://127.0.0.1:9", "ws://127.0.0.1:9/v1/ws", "");
    let routes = FanRoutes::of_group("maya", resolved(&list[..2]), false);
    client
        .seal_notes(&routes, &mut phone, &mut here, |m| m)
        .unwrap();
    let to = client.device_mailbox("maya", "ab").unwrap();
    let mut told = read(&mut laptop, here.outbox_for(&to));
    let first = told.remove(0);
    let gone = crate::InboundEvent::SelfNews {
        sender_identity_key: key(&phone),
        news: OwnNews {
            unlinked: Some(crate::history::Unlinked {
                seq: 1,
                devices: vec![key(&tablet)],
            }),
            ..Default::default()
        },
    };
    assert_eq!(format!("{first:?}"), format!("{gone:?}"));

    // From the tablet, about the primary or about the laptop, it is nothing.
    let by_tablet = OwnNews {
        unlinked: Some(crate::history::Unlinked {
            seq: 9,
            devices: vec![key(&phone), key(&laptop)],
        }),
        ..Default::default()
    };
    there.apply(&crate::InboundEvent::SelfNews {
        sender_identity_key: key(&tablet),
        news: by_tablet,
    });
    assert!(there.is_own_device(&key(&phone)) && there.is_own_device(&key(&laptop)));
    assert!(there.is_own_device(&key(&tablet)));

    there.apply(&first);
    assert!(!there.is_own_device(&key(&tablet)));
    assert!(there.is_own_device(&key(&phone)) && there.is_own_device(&key(&laptop)));
    let block = crate::history::SetAt {
        set: crate::history::OwnSetting::Blocked {
            of: "bob-key".into(),
            on: true,
            name: None,
        },
        at: u64::MAX,
        by: "cd".into(),
    };
    there.apply(&crate::InboundEvent::SelfNews {
        sender_identity_key: key(&tablet),
        news: OwnNews {
            set: vec![block],
            ..Default::default()
        },
    });
    assert!(there.take_adopted().is_empty(), "the tablet set something");
    let before = there.pin_roster("maya", 0, 0, &key(&phone), list.clone());
    assert!(before.is_err() && !there.is_own_device(&key(&tablet)));
    // Told twice, or late: the same.
    there.apply(&first);
    let mut later = there.clone();
    later
        .pin_roster("maya", 0, 2, &key(&phone), list.clone())
        .unwrap();
    later.apply(&first);
    assert!(later.is_own_device(&key(&tablet)), "linked anew since");
}

/// Two are unlinked before anybody could be told: both are in the word that goes.
#[test]
fn who_was_unlinked_is_told_together() {
    let l = laptop();
    let mut h = l.history;
    h.set_self_device("0", true);
    h.keep_note_news(Vec::new());
    h.tell_of_unlinked(2, vec!["a".into()]);
    h.tell_of_note("n");
    h.tell_of_unlinked(3, vec!["b".into()]);
    h.tell_of_unlinked(3, Vec::new());
    let news = h.take_note_news();
    let said: Vec<_> = news.iter().filter_map(|n| n.unlinked.as_ref()).collect();
    assert_eq!((said.len(), said[0].seq), (1, 3));
    let mut all = said[0].devices.clone();
    all.sort();
    assert_eq!(all, ["a", "b"]);
    assert!(news[0].unlinked.is_some() && news.len() == 2);
}
