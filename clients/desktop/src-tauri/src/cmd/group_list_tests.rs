//! The lists our device signs for its groups (`group_list`), as far as the stand-in relay goes: it
//! has no key transparency to confirm one with. (`client-core`'s `tests/group_names.rs` signs and
//! sends them against a real one.)

use std::time::Duration;

use client_core::multidevice::Confirmed;
use client_core::{ClientError, GroupMember};

use super::own_order_tests::{linked, Linked};
use crate::call::group_test_mesh::group_with;
use crate::delivery_link::all_is_read_for_tests;
use crate::group_list::{admin_note, kick, member, require_admin, taken_in};
use crate::*;

fn device(device_id: &str, key: &str, signing: &str) -> client_core::history::RosterDevice {
    client_core::history::RosterDevice {
        device_id: device_id.into(),
        identity_key: key.into(),
        signing_key: signing.into(),
    }
}

/// Alice, on the primary device, made a group with bob and dana: its id.
async fn group_of(t: &Linked) -> String {
    let mut s = t.inner.lock().await;
    let alice = s.account.as_ref().unwrap();
    let ring = client_core::callstate::CALL_RING_TIMEOUT_SECS;
    let g = group_with(alice, &[("bob", &t.bob_key), ("dana", "dana-key")], ring);
    let signing = alice.ratchet_ref().signing_key();
    s.history.know_this_device(&t.alice_key, &signing);
    s.history.adopt_group_epoch(&g.epoch);
    g.group_id
}

/// Bob goes by "robert", as key transparency confirmed.
async fn bob_changes_his_name(t: &Linked) {
    let mut s = t.inner.lock().await;
    s.history.note_introduction(&t.bob_key, "robert");
    let resolved = client_core::multidevice::ResolvedDevices {
        primary_key: t.bob_key.clone(),
        roster_seq: None,
        devices: vec![device("0", &t.bob_key, "bob-signs")],
        proven: Vec::new(),
    };
    assert!(s.history.remember_name("robert", &resolved));
}

/// With nothing to sign nothing runs. A list that cannot be confirmed is neither signed nor given
/// up: nobody is sent anything, the task goes on, and stops with the unlock it belongs to.
#[tokio::test]
async fn a_list_is_not_signed_before_it_is_confirmed() {
    let t = linked();
    let group_id = group_of(&t).await;
    let start = async || kick(&t.inner, &t.client, &mut *t.inner.lock().await);
    let unlock = t.inner.lock().await.unlock_seq;
    all_is_read_for_tests(&mut *t.inner.lock().await);
    start().await;
    assert_eq!(t.inner.lock().await.group_list, None);

    t.asked.set_net(crate::call::test_relay::Net::Down);
    bob_changes_his_name(&t).await;
    // Not before what waited at the relay is read: somebody may have left.
    t.inner.lock().await.caught_up = None;
    start().await;
    assert_eq!(t.inner.lock().await.group_list, None);
    all_is_read_for_tests(&mut *t.inner.lock().await);
    start().await;
    assert_eq!(t.inner.lock().await.group_list, Some(unlock));
    tokio::time::sleep(Duration::from_secs(4)).await;
    let mut s = t.inner.lock().await;
    assert_eq!(s.group_list, Some(unlock));
    assert_eq!(s.history.group_admin(&group_id).unwrap().epoch_seq, 0);
    let shown = &s.history.group(&group_id).unwrap().members[1];
    assert_eq!(shown.username, "robert");
    // What comes after a lock is another task's.
    crate::attr_heal::forget(&mut s);
    assert_eq!(s.group_list, None);
}

/// An answer that leaves the list as it was is no reason to ask again at once; one that settles
/// it is.
#[tokio::test]
async fn an_answer_that_changes_nothing_is_not_asked_for_again_at_once() {
    let t = linked();
    let group_id = group_of(&t).await;
    bob_changes_his_name(&t).await;
    let mut s = t.inner.lock().await;
    all_is_read_for_tests(&mut s);
    let signing = s.account.as_ref().unwrap().ratchet_ref().signing_key();
    let due = |s: &Session| {
        s.history
            .new_list(&group_id, &t.alice_key, &signing, "alice")
    };
    let list = due(&s).unwrap();
    let none = Confirmed::Yes { new_admin: None };
    assert_eq!(taken_in(&mut s, &list, Ok(none)), Ok(None));
    // The key he has: nothing is given up by that.
    let same = Confirmed::No(vec![("robert".into(), Some(t.bob_key.clone()))]);
    let error = ClientError::Protocol("no answer".into());
    for answer in [Ok(same), Ok(Confirmed::NotOurs), Err(error)] {
        assert_eq!(taken_in(&mut s, &list, answer), Err(false));
        assert_eq!(due(&s).as_ref(), Some(&list));
    }
    let given_up = Confirmed::No(vec![("robert".into(), None)]);
    assert_eq!(taken_in(&mut s, &list, Ok(given_up)), Err(true));
    assert_eq!(due(&s), None);
}

/// Who can change the members, and why not, from each of our devices.
#[tokio::test]
async fn whether_this_device_can_change_the_members_and_why_not() {
    let t = linked();
    let group_id = group_of(&t).await;
    let mut s = t.inner.lock().await;
    assert_eq!(require_admin(&s, &group_id), Ok(()));
    assert_eq!(admin_note(&s, &group_id), None);

    // Our primary role went to a tablet, which is this device: the phone has the key still.
    let account = s.account.take().unwrap();
    s.account = Some(crate::call::group_test_mesh::account("alice"));
    let tablet = s.account.as_ref().unwrap().ratchet_ref().identity_key();
    let phone_id = "a7".repeat(16);
    let roster = |seq: u64, devices: Vec<client_core::history::RosterDevice>| {
        let update = client_core::multidevice::RosterUpdate::Verified {
            binding_seq: seq,
            seq,
            primary_key: devices[0].identity_key.clone(),
            devices: devices.clone(),
        };
        let resolved = client_core::multidevice::ResolvedDevices {
            primary_key: devices[0].identity_key.clone(),
            roster_seq: Some(seq),
            devices,
            proven: Vec::new(),
        };
        (resolved, update)
    };
    let signs = s.account.as_ref().unwrap().ratchet_ref().signing_key();
    let us = device("0", &tablet, &signs);
    let phone = |id: &str| device(id, &t.alice_key, &account.ratchet_ref().signing_key());
    let learn = |s: &mut Session, seq: u64, devices: Vec<client_core::history::RosterDevice>| {
        let (resolved, update) = roster(seq, devices);
        let taken = s.history.apply_resolved("alice", &resolved, &update);
        taken.unwrap();
        resolved
    };
    // (As far as this device can tell, the phone was a linked one all along.)
    let both = learn(&mut s, 8, vec![us.clone(), phone(&phone_id)]);
    s.history.adopt_self(&both);
    let why = require_admin(&s, &group_id).unwrap_err();
    assert!(why.contains("made on another device of yours"), "{why}");
    learn(&mut s, 9, vec![phone("0")]);
    learn(&mut s, 10, vec![us.clone(), phone(&phone_id)]);
    let why = require_admin(&s, &group_id).unwrap_err();
    assert!(
        why.contains("the device that was your primary before"),
        "{why}"
    );
    assert_eq!(admin_note(&s, &group_id), Some(why));
    learn(&mut s, 11, vec![us]);
    let why = require_admin(&s, &group_id).unwrap_err();
    assert!(
        why.starts_with("Nobody can change this group's members"),
        "{why}"
    );

    // And on a device of a member who is not the admin.
    drop(account);
    s.history = History::new();
    assert!(require_admin(&s, &group_id)
        .unwrap_err()
        .contains("only the group admin"));
    assert_eq!(admin_note(&s, &group_id), None);
}

/// Two members may be shown under one name: the page says which it means by the key.
#[test]
fn a_member_is_picked_by_key() {
    let one = |name: &str, key: &str| GroupMember {
        username: name.into(),
        identity_key: key.into(),
    };
    let g = client_core::GroupRecord {
        members: vec![one("dana", "k1"), one("dana", "k2")],
        ..Default::default()
    };
    assert_eq!(member(&g, "dana", Some("k2")).unwrap().identity_key, "k2");
    assert_eq!(member(&g, " dana ", None).unwrap().identity_key, "k1");
    assert!(member(&g, "dana", Some("k3")).is_err());
    assert!(member(&g, "eli", None).is_err());
}
