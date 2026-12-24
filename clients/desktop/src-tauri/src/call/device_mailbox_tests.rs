//! What a call sends to a contact's device is posted where that device reads and sealed for it —
//! a linked device too, which has a mailbox of its own — and each device gets it once.
//!
//! Real accounts, sessions, rosters and sealing. Bob is in calls with Carol, who has two
//! devices; everything he sends her is taken to the mailbox it names and opened there.

use std::time::Duration;

use super::group_test_mesh::{account, device_with, group_with, offer, ring_by, ticket};
use super::group_test_mesh::{Device, Group, Ring};
use crate::*;
use client_core::callstate::{random_call_id, CallTerminalReason, CALL_RING_TIMEOUT_SECS};
use client_core::history::RosterDevice;
use client_core::PRIMARY_DEVICE_ID;

struct Two {
    g: Group,
    bob: Device,
    /// The one that rings: a member of the group, with one device.
    alice: Device,
    /// Reads the account's mailbox.
    primary: Device,
    linked: Device,
    linked_id: String,
}

/// Carol's two devices as everybody knows them. `moved`: her account's primary role went to her
/// other device, and the group (and Bob's contact) still has the key of the one that had it, a
/// linked device now.
async fn two(moved: bool) -> Two {
    let (mut alice, mut listed) = (account("alice"), account("carol"));
    let mut other = account("carol");
    let mut bob = account("bob");
    for bundle in [
        alice.ratchet().create_bundle(),
        listed.ratchet().create_bundle(),
        other.ratchet().create_bundle(),
    ] {
        bob.ratchet().establish_outbound(&bundle).unwrap();
    }
    let key = |a: &crypto_core::Account| a.ratchet_ref().identity_key();
    let g = group_with(
        &alice,
        &[("bob", &key(&bob)), ("carol", &key(&listed))],
        CALL_RING_TIMEOUT_SECS,
    );
    let of = |account: crypto_core::Account| {
        let key = account.ratchet_ref().identity_key();
        device_with(&g, account, &key)
    };
    let (primary, linked) = if moved {
        (other, listed)
    } else {
        (listed, other)
    };
    let t = Two {
        bob: of(bob),
        alice: of(alice),
        primary: of(primary),
        linked: of(linked),
        linked_id: random_call_id(),
        g,
    };
    let roster = |id: &str, key: &str| RosterDevice {
        device_id: id.into(),
        identity_key: key.into(),
        signing_key: String::new(),
    };
    for dev in [&t.bob, &t.alice, &t.primary, &t.linked] {
        let mut s = dev.inner.lock().await;
        s.multi_device = true;
        let devices = vec![
            roster(PRIMARY_DEVICE_ID, &t.primary.key),
            roster(&t.linked_id, &t.linked.key),
        ];
        s.history
            .pin_roster("carol", 1, 1, &t.primary.key, devices)
            .unwrap();
    }
    for dev in [&t.primary, &t.linked] {
        let mut s = dev.inner.lock().await;
        s.history.set_self_primary_key(&t.primary.key);
        if dev.key == t.linked.key {
            s.history.set_self_device(&t.linked_id, false);
        }
    }
    t
}

/// What arrived at each device.
#[derive(Default)]
struct Arrived {
    alice: Vec<InboundEvent>,
    primary: Vec<InboundEvent>,
    linked: Vec<InboundEvent>,
}

impl Arrived {
    fn counts(&self) -> (usize, usize, usize) {
        (self.alice.len(), self.primary.len(), self.linked.len())
    }
}

impl Two {
    fn mailbox(&self, name: &str, id: &str) -> String {
        self.bob.client.device_mailbox(name, id).unwrap()
    }

    /// Each envelope at the device whose mailbox it names, which must be able to open it.
    async fn deliver(&self, sent: &[client_core::Envelope]) -> Arrived {
        let mut arrived = Arrived::default();
        for envelope in sent {
            let to = envelope.to.as_str();
            let (who, dev, events) = if to == self.mailbox("carol", &self.linked_id) {
                ("Carol's linked device", &self.linked, &mut arrived.linked)
            } else if to == self.mailbox("carol", PRIMARY_DEVICE_ID) {
                ("Carol's primary", &self.primary, &mut arrived.primary)
            } else if to == self.mailbox("alice", PRIMARY_DEVICE_ID) {
                ("Alice", &self.alice, &mut arrived.alice)
            } else {
                panic!("posted to nobody's mailbox: {to}");
            };
            let event = dev.open(envelope).await;
            events.push(event.unwrap_or_else(|| panic!("{who} cannot open what it got")));
        }
        arrived
    }

    /// What Bob has queued since, delivered.
    async fn controls(&self) -> Arrived {
        let sent = self.bob.controls().await;
        let settled: Vec<_> = sent.iter().map(|e| (e.clone(), true)).collect();
        let mut s = self.bob.inner.lock().await;
        s.history.call_outbox_settle(&settled, now_secs());
        drop(s);
        self.deliver(&sent).await
    }

    /// A ring of the group that Carol's linked device started.
    fn linked_ring(&self) -> Ring {
        let mut ring = ring_by("carol", &self.linked.key, CALL_RING_TIMEOUT_SECS);
        ring.coordinator.device_id = self.linked_id.clone();
        ring.coordinator.reply_to_mailbox = self.mailbox("carol", &self.linked_id);
        ring
    }

    /// Its offer to Bob.
    fn linked_offer(&self, ring: &Ring) -> InboundEvent {
        let mut event = offer(&self.g.group_id, ring, "carol", &self.linked.key, &ticket());
        if let InboundEvent::GroupCallOfferedV2 {
            caller_device_id, ..
        } = &mut event
        {
            *caller_device_id = self.linked_id.clone();
        }
        event
    }

    /// A 1:1 call with Carol's linked device, which called Bob (or whom he called).
    async fn one_to_one(&self, caller: bool) -> CallCtl {
        let mut call = crate::call::system::tests::a_call(&random_call_id(), &random_call_id());
        call.peer_username = "carol".into();
        call.peer_key = self.linked.key.clone();
        call.peer_device_key = self.linked.key.clone();
        call.peer_reply_to_mailbox = self.mailbox("carol", &self.linked_id);
        call.caller = caller;
        call.clock = CallClock::connected_for(30);
        call
    }
}

fn group_terminal(event: &InboundEvent) -> Option<CallTerminalReason> {
    match event {
        InboundEvent::GroupCallTerminalV2 { reason, .. } => Some(*reason),
        _ => None,
    }
}

fn group_reasons(events: &[InboundEvent]) -> Vec<Option<CallTerminalReason>> {
    events.iter().map(group_terminal).collect()
}

/// A ring by Carol's linked device, which Alice has joined: Bob declines, in the app and from
/// the notification. Both hear it, at the device that is in the call, and it takes him for not
/// coming.
#[tokio::test]
async fn a_declined_group_ring_is_told_to_the_linked_device_that_rings() {
    let _device = crate::test_device::share().await;
    for from_the_shade in [false, true] {
        let t = two(false).await;
        let ring = t.linked_ring();
        t.linked.in_call(&t.g, &ring).await;
        {
            let mut s = t.linked.inner.lock().await;
            let call = s.group_call.as_mut().unwrap();
            call.legs_added.insert(t.bob.key.clone());
        }
        t.bob.deliver(t.linked_offer(&ring)).await;
        t.bob
            .deliver(offer(
                &t.g.group_id,
                &ring,
                "alice",
                &t.alice.key,
                &ticket(),
            ))
            .await;
        let handle = {
            let s = t.bob.inner.lock().await;
            let offer = s.group_incoming.as_ref().expect("ringing");
            assert_eq!(offer.offers.len(), 2);
            offer.ring_handle.clone()
        };
        if from_the_shade {
            let tap = serde_json::json!({ "action": "decline_call", "call_id": handle });
            crate::push::notif_action(&t.bob.inner, &tap.to_string()).await;
        } else {
            super::group_end::group_call_decline_inner(&t.bob.inner)
                .await
                .unwrap();
        }
        let mut arrived = t.controls().await;
        let declined = vec![Some(CallTerminalReason::DeclinedHere)];
        assert_eq!(group_reasons(&arrived.linked), declined);
        assert_eq!(group_reasons(&arrived.alice), declined);
        assert_eq!(arrived.primary.len(), 0, "it is not in the call");

        // And the linked device acts on it.
        let word = arrived.linked.remove(0);
        super::group_signal::handle_group_answer_signal(&t.linked.inner, &t.linked.client, word)
            .await;
        let s = t.linked.inner.lock().await;
        let call = s.group_call.as_ref().expect("its call goes on");
        assert!(!call.legs_added.contains(&t.bob.key), "Bob is not coming");
    }
}

/// Bob is in a call when Carol's linked device rings the group: it is told he is busy.
#[tokio::test]
async fn busy_is_told_to_the_linked_device_that_rings() {
    let t = two(false).await;
    t.bob.inner.lock().await.call = Some(crate::call::system::tests::a_call(
        &random_call_id(),
        &random_call_id(),
    ));
    t.bob.deliver(t.linked_offer(&t.linked_ring())).await;
    assert!(t.bob.inner.lock().await.group_incoming.is_none());
    let arrived = t.controls().await;
    assert_eq!(
        group_reasons(&arrived.linked),
        [Some(CallTerminalReason::Busy)]
    );
    assert_eq!(arrived.counts(), (0, 0, 1));
}

/// A call with Carol's linked device drops: Bob's offer to resume it reaches the device that was
/// in it, and the account's other device as every offer does — one copy each.
#[tokio::test]
async fn a_resume_offer_reaches_the_linked_device_in_the_call() {
    // The end with the smaller key is the one that offers.
    let mut t = two(false).await;
    while t.bob.key > t.linked.key {
        t = two(false).await;
    }
    let call = t.one_to_one(false).await;
    let room = call.call_id.clone();
    t.bob.inner.lock().await.reconnect = Some(PendingReconnect::of(&call));
    let task = tokio::spawn(super::resume_offer::reoffer(
        t.bob.inner.clone(),
        t.bob.client.clone(),
        room.clone(),
    ));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while t.bob.asked.posted.lock().unwrap().len() < 2 {
        assert!(tokio::time::Instant::now() < deadline, "no offer went out");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // One offer's copies go out together; the next offer is seconds away.
    task.abort();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let posted: Vec<client_core::Envelope> = t
        .bob
        .take_posted()
        .into_iter()
        .map(|envelope| serde_json::from_value(envelope).unwrap())
        .collect();
    let arrived = t.deliver(&posted).await;
    assert_eq!(arrived.counts(), (0, 1, 1));
    for event in arrived.primary.iter().chain(&arrived.linked) {
        assert!(
            matches!(event, InboundEvent::CallOfferedV2 { resume_of, .. } if *resume_of == room)
        );
    }
}

/// Such a call ends at Bob's: the one that called tells every device of the other's, the one
/// that was called tells the device that called. One copy each.
#[tokio::test]
async fn the_end_of_a_call_reaches_the_linked_device_in_it() {
    for (caller, told) in [(true, (0, 1, 1)), (false, (0, 0, 1))] {
        let t = two(false).await;
        let call = t.one_to_one(caller).await;
        t.bob.inner.lock().await.call = Some(call);
        call_hangup_inner(&t.bob.inner).await.unwrap();
        let arrived = t.controls().await;
        assert_eq!(arrived.counts(), told, "caller: {caller}");
        for event in arrived.primary.iter().chain(&arrived.linked) {
            assert!(matches!(event, InboundEvent::CallTerminalV2 { .. }));
        }
    }
}

/// Carol's linked device answers: it is told that it won, and her primary that it can stop
/// ringing. One copy each, in a 1:1 call and in a group's.
#[tokio::test]
async fn a_winner_on_a_linked_device_is_named_once_to_each() {
    let t = two(false).await;
    let mailbox = t.mailbox("carol", &t.linked_id);
    let (instance, offer, nonce) = (random_call_id(), random_call_id(), random_call_id());
    send_call_winner_everywhere(
        &t.bob.client,
        &mut *t.bob.inner.lock().await,
        "carol",
        &t.linked.key,
        &instance,
        &offer,
        &nonce,
        &t.linked_id,
        &mailbox,
    )
    .unwrap();
    assert_eq!(t.controls().await.counts(), (0, 1, 1));
    super::group_control::send_group_call_winner_everywhere(
        &t.bob.client,
        &mut *t.bob.inner.lock().await,
        "carol",
        &t.linked.key,
        &mailbox,
        &t.g.group_id,
        &instance,
        &offer,
        &nonce,
        &t.linked_id,
    )
    .unwrap();
    assert_eq!(t.controls().await.counts(), (0, 1, 1));
}

/// The group lists Carol with the key of the device that was her primary, a linked one now. What
/// a call tells every member, and the offer that brings a pair back, reach both her devices.
#[tokio::test]
async fn a_member_listed_with_a_linked_device_is_reached_on_both() {
    let t = two(true).await;
    let listed = t.g.members.iter().find(|(name, _)| name == "carol");
    assert_eq!(listed.unwrap().1, t.linked.key);
    super::group_control::send_group_call_terminal_everywhere(
        &t.bob.client,
        &mut *t.bob.inner.lock().await,
        &t.g.group_id,
        &t.g.ring.call_instance,
        &t.g.ring.ring_id,
        &t.g.ring.coordinator,
        CallTerminalReason::DeclinedHere,
    );
    assert_eq!(t.controls().await.counts(), (1, 1, 1));
    let offers = super::group_recover::seal_group_offer(
        &t.bob.client,
        &mut *t.bob.inner.lock().await,
        &t.g.group_id,
        &t.g.ring.call_instance,
        &t.g.ring.ring_id,
        &t.g.ring.coordinator,
        "carol",
        &ticket(),
    )
    .unwrap();
    assert_eq!(t.deliver(&offers).await.counts(), (0, 1, 1));
}

/// Carol's name leads to another key than Bob has accepted for her. As with a message, he is told
/// before anything goes to it: no ring, no "typing". Once he has accepted the change, both go.
#[tokio::test]
async fn nothing_goes_to_a_name_whose_new_key_is_not_accepted_yet() {
    let t = two(false).await;
    let bob = &t.bob;
    let carol = contact_for("carol", &t.primary.key);
    let typing = || async {
        let mut s = bob.inner.lock().await;
        let sess = &mut *s;
        let account = sess.account.as_mut().unwrap();
        let sent = bob
            .client
            .prepare_typing_fanout(account, &sess.history, &carol, true);
        sent.unwrap().len()
    };
    let ring = || crate::call::route::resolve_call_contact(&bob.inner, &bob.client, "carol");
    assert_eq!(typing().await, 2);
    assert_eq!(ring().await.unwrap().identity_key, t.primary.key);

    let device = RosterDevice {
        device_id: PRIMARY_DEVICE_ID.into(),
        identity_key: "another-key".into(),
        signing_key: "signs".into(),
    };
    let resolved = client_core::multidevice::ResolvedDevices {
        primary_key: "another-key".into(),
        roster_seq: Some(0),
        devices: vec![device.clone()],
        proven: Vec::new(),
    };
    let update = client_core::multidevice::RosterUpdate::Verified {
        binding_seq: 2,
        seq: 0,
        primary_key: "another-key".into(),
        devices: vec![device],
    };
    let mut s = bob.inner.lock().await;
    s.history
        .apply_resolved("carol", &resolved, &update)
        .unwrap();
    drop(s);
    assert_eq!(typing().await, 0);
    assert_eq!(ring().await.unwrap_err(), "KEY_CHANGED");

    let mut s = bob.inner.lock().await;
    s.history.pin_contact("carol", "another-key", false);
    assert!(!s.history.key_changed("carol"));
}
