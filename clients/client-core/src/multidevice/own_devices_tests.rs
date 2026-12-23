//! What a device never does with its own account's roster: seal anything to itself. And what
//! a member's device is owed while nothing is known of the member.

use super::*;
use crate::history::{GroupRecord, Owed, RosterDevice, WhyLeftOut};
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
