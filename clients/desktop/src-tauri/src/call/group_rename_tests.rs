//! Group calls with a member who changed their username, while the group's list has the old one:
//! the key says who it is. Known under the new name here or not, whoever they are to us, they ring
//! us, answer our rings, are one person in the call, and come back into it.

use std::time::Duration;

use client_core::callstate::{CallTerminalReason, CALL_RING_TIMEOUT_SECS, CALL_SIGNAL_TTL_SECS};
use client_core::InboundEvent;

use super::group_people::people;
use super::group_recover::{Cadence, CADENCE};
use super::group_recover_mesh::*;
use super::group_signal::handle_group_answer_signal;
use super::group_test_mesh::Group;
use super::group_test_mesh::*;
use crate::*;

/// `dev` knows that the holder of `key`, whom the group lists as `was`, goes by `now`.
async fn knows(dev: &Device, key: &str, was: &str, now: &str) {
    let mut s = dev.inner.lock().await;
    let resolved = |signer: &str| client_core::multidevice::ResolvedDevices {
        primary_key: key.into(),
        roster_seq: None,
        devices: vec![client_core::history::RosterDevice {
            device_id: "0".into(),
            identity_key: key.into(),
            signing_key: signer.into(),
        }],
        proven: Vec::new(),
    };
    s.history.note_introduction(key, now);
    assert!(s.history.remember_name(now, &resolved("signs")), "{was}");
}

async fn shown(dev: &Device, g: &Group) -> Vec<String> {
    let s = dev.inner.lock().await;
    let members = &s.history.group(&g.group_id).unwrap().members;
    members.iter().map(|m| m.username.clone()).collect()
}

fn mailbox(dev: &Device, name: &str) -> String {
    dev.client.device_mailbox(name, "0").unwrap()
}

/// Carol, "caz" by now, starts a call: it rings, whether her new name is known here or not, and
/// whichever of her names the ring gives. She is shown under the one the group shows her by, and
/// answered where a name known to be hers leads.
#[tokio::test]
async fn a_call_started_by_a_renamed_member_rings() {
    let _device = crate::test_device::share().await;
    for (known, says) in [
        (false, "caz"),
        (false, "carol"),
        (true, "caz"),
        (true, "carol"),
    ] {
        for contact in [false, true] {
            let g = group(CALL_RING_TIMEOUT_SECS);
            let bob = device_knowing(&g, account("bob"), BOB, |_| contact);
            if known {
                knows(&bob, CAROL, "carol", "caz").await;
            }
            let ring = ring_by(says, CAROL, CALL_RING_TIMEOUT_SECS);
            bob.deliver(offer(&g.group_id, &ring, says, CAROL, &ticket()))
                .await;
            let s = bob.inner.lock().await;
            let case = format!("known {known}, says {says}, contact {contact}");
            let rung = s.group_incoming.as_ref().expect(&case);
            let shown = if known { "caz" } else { "carol" };
            assert_eq!(rung.rang_by_username, shown, "{case}");
            assert_eq!(rung.offers[CAROL].0, shown, "{case}");
            let to = if known { says } else { "carol" };
            assert_eq!(rung.coordinator.username, to, "{case}");
            assert_eq!(rung.coordinator.reply_to_mailbox, mailbox(&bob, to));
        }
    }
}

/// The key says who it is, and never the name: a device the group does not list does not ring, a
/// call's starter is answered where a name of theirs leads, and nowhere else.
#[tokio::test]
async fn members_are_told_by_their_key() {
    let _device = crate::test_device::share().await;
    let g = group(CALL_RING_TIMEOUT_SECS);
    let bob = device(&g, "bob", BOB);
    let ring = ring_by("carol", "q-key-other", CALL_RING_TIMEOUT_SECS);
    bob.deliver(offer(&g.group_id, &ring, "carol", "q-key-other", &ticket()))
        .await;
    assert!(bob.inner.lock().await.group_incoming.is_none());

    // Dave passes on the ring of a call that Carol started, and has her under another's name.
    let ring = ring_by("zoe", CAROL, CALL_RING_TIMEOUT_SECS);
    bob.deliver(offer(&g.group_id, &ring, "dave", DAVE, &ticket()))
        .await;
    let rung = bob.inner.lock().await.group_incoming.take().unwrap();
    assert_eq!(rung.coordinator.username, "carol");
    assert_eq!(rung.coordinator.reply_to_mailbox, mailbox(&bob, "carol"));

    let mut ring = ring_by("carol", CAROL, CALL_RING_TIMEOUT_SECS);
    ring.coordinator.reply_to_mailbox = mailbox(&bob, "zoe");
    bob.deliver(offer(&g.group_id, &ring, "carol", CAROL, &ticket()))
        .await;
    assert!(bob.inner.lock().await.group_incoming.is_none());
}

/// Carol, renamed, is in Bob's call. Whatever name her offers bring, she has one tile, under one
/// name for as long as the call runs — also when her new name becomes known, or a new list comes,
/// while it does — and her leave takes her out of it.
#[tokio::test]
async fn a_renamed_member_is_one_person_for_as_long_as_the_call_runs() {
    let _device = crate::test_device::share().await;
    let g = group(CALL_RING_TIMEOUT_SECS);
    let bob = device(&g, "bob", BOB);
    bob.in_call(&g, &g.ring).await;
    let names = || async {
        let mut s = bob.inner.lock().await;
        crate::group_list::follow_calls(&mut s);
        let gc = s.group_call.as_ref().unwrap();
        let people = people(&s, gc, now_secs());
        people.into_iter().map(|p| p.username).collect::<Vec<_>>()
    };
    let hears = |key: &'static str| {
        let (inner, call) = (bob.inner.clone(), g.ring.call_instance.clone());
        async move {
            let mut s = inner.lock().await;
            super::group_recover::mark_heard(&mut s, &call, key)
        }
    };
    names().await;
    for says in ["caz", "carol"] {
        bob.deliver(offer(&g.group_id, &g.ring, says, CAROL, &ticket()))
            .await;
        assert_eq!(names().await, ["carol"], "on her way in as {says}");
    }
    assert_eq!(hears(CAROL).await, "carol");
    knows(&bob, CAROL, "carol", "caz").await;
    assert_eq!(names().await, ["carol"]);
    bob.deliver(offer(&g.group_id, &g.ring, "caz", CAROL, &ticket()))
        .await;
    assert_eq!(names().await, ["carol"]);
    let leaves = terminal(&g, CAROL, CallTerminalReason::DeclinedHere);
    handle_group_answer_signal(&bob.inner, &bob.client, leaves).await;
    {
        let s = bob.inner.lock().await;
        let gc = s.group_call.as_ref().unwrap();
        assert!(gc.departed.contains("carol"));
        gc.connected.lock().unwrap().remove(CAROL);
    }
    assert_eq!(names().await, Vec::<String>::new());
    // The call is over: the group shows the name she has.
    bob.inner.lock().await.group_call = None;
    crate::group_list::follow_calls(&mut *bob.inner.lock().await);
    assert_eq!(shown(&bob, &g).await, ["alice", "bob", "caz", "dave"]);
}

/// The call of three, one of them renamed (`known`: the others know). `older`: their app gives
/// its present name in calls, and not the one the list has.
async fn renamed_mesh(cadence: Cadence, known: bool, older: bool) -> std::sync::Arc<Mesh> {
    let mesh = mesh_with(cadence, true).await;
    let carol = mesh.nodes.iter().find(|n| n.name == "carol").unwrap();
    {
        let mut s = carol.dev.inner.lock().await;
        s.account.as_mut().unwrap().rename("caz").unwrap();
        s.history.set_self_primary_key(&carol.dev.key);
        if !older {
            s.history.note_own_rename("carol", "caz");
        }
    }
    for node in mesh.nodes.iter().filter(|n| n.name != "carol" && known) {
        crate::group_list::follow_calls(&mut *node.dev.inner.lock().await);
        knows(&node.dev, &carol.dev.key, "carol", "caz").await;
    }
    mesh
}

/// A pair with the renamed member that drops comes back, whichever end brings it back.
#[tokio::test]
async fn a_pair_with_a_renamed_member_comes_back() {
    let _device = crate::test_device::share().await;
    for (known, older) in [(false, false), (false, true), (true, false), (true, true)] {
        let mesh = renamed_mesh(CADENCE, known, older).await;
        let carol = mesh.nodes.iter().position(|n| n.name == "carol").unwrap();
        let case = format!("known {known}, older {older}");
        mesh.drop_pairs(|a, b| a == carol || b == carol).await;
        mesh.back(Duration::from_secs(60)).await;
        for (k, node) in mesh.nodes.iter().enumerate() {
            let s = node.dev.inner.lock().await;
            let gc = s.group_call.as_ref().unwrap();
            let mut names: Vec<String> = gc.connected.lock().unwrap().values().cloned().collect();
            names.sort();
            names.dedup();
            assert_eq!(names.len(), 2, "{case}, at {k}: {names:?}");
            assert!(!names.contains(&"caz".to_string()), "{case}, at {k}");
        }
    }
}

/// The renamed member answers a ring: she is named the winner, where she reads.
#[tokio::test]
async fn a_renamed_member_who_answers_is_told_so() {
    let _device = crate::test_device::share().await;
    for known in [false, true] {
        for says in ["caz", "carol"] {
            let mesh = renamed_mesh(CADENCE, known, false).await;
            let alice = mesh.nodes.iter().find(|n| n.name == "alice").unwrap();
            let carol = mesh.nodes.iter().find(|n| n.name == "carol").unwrap();
            let claim = InboundEvent::GroupCallAnswerClaimedV2 {
                sender_identity_key: carol.dev.key.clone(),
                group_id: mesh.g.group_id.clone(),
                call_instance_id: mesh.g.ring.call_instance.clone(),
                ring_id: mesh.g.ring.ring_id.clone(),
                claim_nonce: client_core::callstate::random_call_id(),
                answering_device_id: "0".into(),
                reply_to_mailbox: mailbox(&carol.dev, says),
                expires_at: now_secs() + CALL_SIGNAL_TTL_SECS,
            };
            handle_group_answer_signal(&alice.dev.inner, &alice.dev.client, claim).await;
            let sent = alice.dev.controls().await;
            let mut told = Vec::new();
            for envelope in &sent {
                if let Some(InboundEvent::GroupCallWinnerV2 { .. }) = carol.dev.open(envelope).await
                {
                    told.push(envelope.to.as_str().to_string());
                }
            }
            let to = if known { says } else { "carol" };
            assert_eq!(
                told,
                [mailbox(&carol.dev, to)],
                "known {known}, says {says}"
            );
        }
    }
}

/// What a renamed member calls herself in the group's calls: the list's name while it is still
/// hers, so that whoever goes by the list alone knows her; her own once the list has it, or from
/// a device that name never had.
#[tokio::test]
async fn we_go_by_the_lists_name_for_us_while_it_is_ours() {
    let g = group(CALL_RING_TIMEOUT_SECS);
    let carol = device(&g, "caz", CAROL);
    let mut s = carol.inner.lock().await;
    s.history.know_this_device(CAROL, "signs");
    let name = |s: &Session| super::group_control::my_name(s, &g.group_id);
    assert_eq!(name(&s), "caz", "not known to have been ours");
    s.history.note_own_rename("carol", "caz");
    s.history.note_own_name("caz");
    assert_eq!(name(&s), "carol");
    // The list changes while a call she started runs: that call goes on under one name.
    let key = s.account.as_ref().unwrap().ratchet_ref().identity_key();
    let ours = ring_by("carol", &key, CALL_RING_TIMEOUT_SECS).coordinator;
    let in_ours = |s: &Session| super::group_control::my_name_in(s, &g.group_id, &ours);
    s.history.set_self_device(&"c1".repeat(16), false);
    assert_eq!(name(&s), "caz");
    assert_eq!(in_ours(&s), "caz", "not this device's call");
    s.history.set_self_device("0", true);
    s.history.remove_previous_username("carol");
    assert_eq!((name(&s), in_ours(&s)), ("caz".into(), "carol".into()));
    s.history.note_own_rename("carol", "caz");
    s.history.set_self_device("0", true);
    s.history.remove_previous_username("carol");
    assert_eq!(name(&s), "caz");
}
