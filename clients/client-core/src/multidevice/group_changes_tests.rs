//! What keeps a device from being told something of a group, and in which order it is told.

use std::cell::RefCell;
use std::collections::HashSet;

use super::*;
use crate::history::{GroupNews, GroupRecord, Owed, OUTBOX_FULL};

thread_local! {
    /// Devices (their keys) with a session that does not work.
    pub(super) static BROKEN: RefCell<HashSet<String>> = RefCell::default();
}

fn account(name: &str) -> Account {
    crypto_core::create_account_with_username(name, "Test-Password-123!")
        .unwrap()
        .0
}

fn key(account: &Account) -> String {
    account.ratchet_ref().identity_key()
}

/// Maya, in a group with Bob and Carol, each on one device she has a session with.
struct Group {
    client: Client,
    account: Account,
    history: History,
    routes: FanRoutes,
    bob: Target,
    carol: Target,
}

fn group() -> Group {
    let mut maya = account("maya");
    let maya_key = key(&maya);
    let mut members = vec![GroupMember {
        username: "maya".into(),
        identity_key: maya_key.clone(),
    }];
    let resolved = |of: &str| {
        let devices = vec![RosterDevice {
            device_id: crate::PRIMARY_DEVICE_ID.into(),
            identity_key: of.into(),
            signing_key: String::new(),
        }];
        let update = RosterUpdate::Verified {
            binding_seq: 0,
            seq: 1,
            primary_key: of.into(),
            devices: devices.clone(),
        };
        let devices = ResolvedDevices {
            primary_key: of.into(),
            roster_seq: Some(1),
            devices,
            proven: Vec::new(),
        };
        (devices, update)
    };
    let mut routes = FanRoutes::of_group("maya", resolved(&maya_key), false);
    let mut at = Vec::new();
    for name in ["bob", "carol"] {
        let mut theirs = account(name);
        let bundle = theirs.ratchet().create_bundle();
        maya.ratchet().establish_outbound(&bundle).unwrap();
        let member = GroupMember {
            username: name.into(),
            identity_key: key(&theirs),
        };
        routes.add_member(&member, resolved(&member.identity_key), false);
        let mailbox = crate::identity_hash_for(name);
        at.push((mailbox, member.identity_key.clone()));
        members.push(member);
    }
    let group = GroupRecord {
        name: "g".into(),
        members,
        ..Default::default()
    };
    let mut history = History::new();
    history.set_self_primary_key(&maya_key);
    let mut all = serde_json::to_value(&history).unwrap();
    all["groups"] = serde_json::json!({ "g": group });
    let carol = at.pop().unwrap();
    Group {
        client: Client::new("http://127.0.0.1:9", "ws://127.0.0.1:9/v1/ws", ""),
        account: maya,
        history: serde_json::from_value(all).unwrap(),
        routes,
        bob: at.pop().unwrap(),
        carol,
    }
}

impl Group {
    fn tell(&mut self) -> ToldGroup {
        let (account, history) = (&mut self.account, &mut self.history);
        self.client
            .tell_group(&self.routes, account, history, "g", OUTBOX_FULL)
            .unwrap()
    }

    fn react(&mut self, emoji: &str) -> String {
        let news = GroupNews::Reaction {
            msg_id: "m",
            emoji,
            add: true,
        };
        assert!(self.history.tell_group("g", news, now()));
        self.put_down().pop().unwrap()
    }

    /// The ids of what is put down.
    fn put_down(&self) -> Vec<String> {
        let all = self.history.group_changes_in("g");
        all.into_iter().map(|c| c.id).collect()
    }

    /// The ids of what waits in the outbox for `device`.
    fn sealed(&self, device: &Target) -> Vec<String> {
        let its = self.history.outbox_for(&device.0);
        its.iter().map(|e| e.msg_id.clone()).collect()
    }

    /// Everything in the outbox for `device` is in.
    fn is_in(&mut self, device: &Target) {
        for envelope in self.history.outbox_for(&device.0) {
            self.history.outbox_ack(&envelope);
        }
    }
}

/// More to say to a device than waits for it at once: the rest keeps its order behind that, and
/// what is new, which could go at once by itself, does not go past it.
#[test]
fn what_is_new_waits_at_a_device_behind_what_waits_there_already() {
    let mut g = group();
    let bob = g.bob.clone();
    // (A device that got nothing when it was looked for: it is one of those "without".)
    BROKEN.with_borrow_mut(|b| b.insert(bob.1.clone()));
    let first: Vec<_> = (0..OWED_AT_ONCE + 2)
        .map(|i| g.react(&format!("a{i}")))
        .collect();
    g.tell();
    assert_eq!(g.sealed(&g.carol), first);
    assert!(g.sealed(&bob).is_empty());
    BROKEN.with_borrow_mut(HashSet::clear);
    let new = g.react("new");
    g.tell();
    assert_eq!(g.sealed(&bob), first[..OWED_AT_ONCE]);
    g.is_in(&bob);
    g.tell();
    let rest = [&first[OWED_AT_ONCE..], &[new][..]].concat();
    assert_eq!(g.sealed(&bob), rest);
    assert!(g.put_down().is_empty());
}

/// A message to the group that a device is still owed comes before whatever is said after it.
#[test]
fn a_device_gets_what_it_is_owed_of_the_group_first() {
    let mut g = group();
    let (bob, carol) = (g.bob.clone(), g.carol.clone());
    g.history.owe(vec![Owed {
        msg_id: "m".into(),
        convo: "g".into(),
        group: true,
        mailbox: bob.0.clone(),
        key: bob.1.clone(),
        ours: false,
        since: now(),
    }]);
    let id = g.react("a");
    g.tell();
    assert_eq!(g.sealed(&carol), [&*id]);
    assert!(g.sealed(&bob).is_empty());
    g.history.forget_owed("g");
    g.tell();
    assert_eq!(g.sealed(&bob), [id]);
}

/// Something no message can carry holds up nothing: it is dropped, and the caller hears of it.
#[test]
fn what_is_too_long_for_a_message_does_not_keep_the_rest_from_anybody() {
    let mut g = group();
    let name = "a".repeat(40_000);
    let news = GroupNews::Renamed { name: &name };
    assert!(g.history.tell_group("g", news, now()));
    let after = g.react("a");
    let told = g.tell();
    assert!(told.too_long && told.changed && told.failed.is_none());
    for device in [g.bob.clone(), g.carol.clone()] {
        assert_eq!(g.sealed(&device), [&*after]);
    }
    assert!(g.put_down().is_empty());
    assert_eq!(g.tell(), ToldGroup::default(), "said once");
}

/// A session that does not work is not a device without keys: the caller hears of it. The others
/// have it, and that device gets it, in order, when its session does work.
#[test]
fn a_device_that_cannot_be_sealed_for_is_told_apart_from_one_without_keys() {
    let mut g = group();
    let (bob, carol) = (g.bob.clone(), g.carol.clone());
    BROKEN.with_borrow_mut(|b| b.insert(bob.1.clone()));
    let one = g.react("a");
    let told = g.tell();
    let why = told.failed.expect("somebody has to hear of it");
    assert!(why.contains("a session that does not work"), "{why}");
    assert_eq!(g.sealed(&carol), [&*one]);
    let two = g.react("b");
    assert!(g.tell().failed.is_some());
    assert_eq!(g.sealed(&carol), [&*one, &*two]);
    BROKEN.with_borrow_mut(HashSet::clear);
    let told = g.tell();
    assert!(told.failed.is_none() && told.changed);
    assert_eq!(g.sealed(&bob), [one, two]);
    assert!(g.put_down().is_empty());

    // Without keys: that is nobody's fault, and nobody is told.
    let mut g = group();
    let mut dave = account("dave");
    let member = GroupMember {
        username: "dave".into(),
        identity_key: key(&dave),
    };
    let mut all = serde_json::to_value(&g.history).unwrap();
    let members = all["groups"]["g"]["members"].as_array_mut().unwrap();
    members.push(serde_json::to_value(&member).unwrap());
    g.history = serde_json::from_value(all).unwrap();
    let devices = vec![RosterDevice {
        device_id: crate::PRIMARY_DEVICE_ID.into(),
        identity_key: key(&dave),
        signing_key: String::new(),
    }];
    let resolved = ResolvedDevices {
        primary_key: key(&dave),
        roster_seq: Some(1),
        devices: devices.clone(),
        proven: Vec::new(),
    };
    let update = RosterUpdate::Verified {
        binding_seq: 0,
        seq: 1,
        primary_key: key(&dave),
        devices,
    };
    g.routes.add_member(&member, (resolved, update), false);
    let id = g.react("a");
    let told = g.tell();
    assert!(told.failed.is_none(), "{told:?}");
    assert_eq!(g.put_down(), [&*id]);
    let bundle = dave.ratchet().create_bundle();
    g.account.ratchet().establish_outbound(&bundle).unwrap();
    g.tell();
    let at = (crate::identity_hash_for("dave"), key(&dave));
    assert_eq!(g.sealed(&at), [id]);
}
