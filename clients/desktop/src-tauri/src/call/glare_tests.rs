//! Two people calling each other at once (`glare`): whatever order the two calls' offers and
//! controls arrive in, one call is left and it rings, the other leaves nothing behind.
//!
//! Real handlers and real sealing on both ends (`group_test_mesh::real_pair`): the pair's owner
//! has the smaller key, so between two devices that both keep the rule its call goes on. The
//! orders themselves, and a peer from before the rule, are also run over the bare rule in
//! `client_core::callglare`.

use std::time::Duration;

use client_core::callglare::GLARE_CAP;
use client_core::callstate::{
    random_call_id, CallTerminalReason, CALL_RING_TIMEOUT_SECS, CALL_SIGNAL_TTL_SECS,
};

use super::group_test_mesh::{real_pair, Device, Pair};
use super::ring_out_tests::{chips, deliver_controls, place_call_by};
use super::self_signal::handle_self_call_terminal;
use crate::engine::observed;
use crate::*;

const NOTHING: [&str; 0] = [];

/// The two devices, neither calling yet.
struct Two {
    pair: Pair,
}

impl Two {
    async fn new() -> Two {
        let pair = real_pair();
        for (at, other) in [(&pair.owner, &pair.peer), (&pair.peer, &pair.owner)] {
            let bundle = {
                let mut s = other.inner.lock().await;
                s.account.as_mut().unwrap().ratchet().create_bundle()
            };
            let mut s = at.inner.lock().await;
            let account = s.account.as_mut().unwrap();
            if !account.ratchet_ref().has_session(&other.key) {
                account.ratchet().establish_outbound(&bundle).unwrap();
            }
            s.history.set_self_primary_key(&at.key);
        }
        Two { pair }
    }

    /// Whose call goes on.
    fn first(&self) -> &Device {
        &self.pair.owner
    }

    fn second(&self) -> &Device {
        &self.pair.peer
    }

    /// `first` (or `second`) presses the button: its call rings out, and the offer is on its way
    /// — opened, as it will be when it arrives.
    async fn calls(&self, first: bool) -> InboundEvent {
        self.calls_with(first, CALL_RING_TIMEOUT_SECS).await
    }

    async fn calls_with(&self, first: bool, ring_left: u64) -> InboundEvent {
        let owner = (&self.pair.owner, self.pair.owner_name);
        let peer = (&self.pair.peer, self.pair.peer_name);
        let (from, to) = if first { (owner, peer) } else { (peer, owner) };
        let (offer, _, _) = place_call_by(from.0, to, ring_left).await;
        to.0.open(&offer).await.expect("the offer opens")
    }

    async fn hears(&self, first: bool, event: &InboundEvent) {
        let at = if first { self.first() } else { self.second() };
        handle_call_signal(&at.inner, &at.client, event.clone()).await;
    }

    /// Every control either has sent, delivered, until there is nothing more to say.
    async fn settle(&self) {
        for _ in 0..3 {
            deliver_controls(self.first(), self.second()).await;
            deliver_controls(self.second(), self.first()).await;
        }
    }

    /// `first`'s call is the only one, and it rings at `second`.
    async fn only_the_firsts_call_rings(&self, how: &str) {
        let a = self.first().inner.lock().await;
        let ours = a.call.as_ref().unwrap_or_else(|| panic!("{how}: no call"));
        assert!(super::glare::unanswered(ours), "{how}");
        assert!(a.incoming.is_none(), "{how}: both ring");
        assert!(a.held_offers.is_empty(), "{how}: still held");
        assert!(a.busy_rings.is_empty(), "{how}");
        let b = self.second().inner.lock().await;
        assert!(b.call.is_none(), "{how}: two calls");
        let ring = b
            .incoming
            .as_ref()
            .unwrap_or_else(|| panic!("{how}: no ring"));
        assert_eq!(ring.call_instance_id, ours.call_instance_id, "{how}");
        drop((a, b));
        self.nothing_written(how).await;
    }

    async fn nothing_written(&self, how: &str) {
        let (a, b) = (self.first(), self.second());
        assert_eq!(chips(a, b).await, NOTHING, "{how}: the first's chat");
        assert_eq!(chips(b, a).await, NOTHING, "{how}: the second's chat");
    }

    /// Neither calling, nothing said and nothing written, for another round between the same two
    /// (making an account is what costs time here).
    async fn afresh(&self) {
        self.end().await;
        for (at, other) in [(self.first(), self.second()), (self.second(), self.first())] {
            let mut s = at.inner.lock().await;
            s.call = None;
            s.history
                .call_outbox_reap(now_secs() + 10 * CALL_SIGNAL_TTL_SECS);
            s.history.delete_conversation(&other.key);
        }
    }

    /// (Rings are ended on the test's thread.)
    async fn end(&self) {
        for at in [self.first(), self.second()] {
            let _ = call_decline_inner(&at.inner).await;
        }
    }
}

/// The offer as a version from before the rule sends it.
fn from_before(mut offer: InboundEvent) -> InboundEvent {
    if let InboundEvent::CallOfferedV2 { caps, .. } = &mut offer {
        caps.retain(|cap| cap != GLARE_CAP);
    }
    offer
}

async fn rings(at: &Device) -> bool {
    at.inner.lock().await.incoming.is_some()
}

/// Until `at` rings (a held call is looked at five times a second).
async fn comes_to_ring(at: &Device) {
    for _ in 0..100 {
        if rings(at).await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the held call never rang");
}

fn permutations(items: &[u8]) -> Vec<Vec<u8>> {
    if items.is_empty() {
        return vec![Vec::new()];
    }
    let mut out = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let mut rest = items.to_vec();
        rest.remove(i);
        for mut tail in permutations(&rest) {
            tail.insert(0, *item);
            out.push(tail);
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Both calls ring out before either offer arrives. The offers — each twice, as the fan's
/// copies do — and the controls that follow, in every order.
#[tokio::test]
async fn whatever_arrives_first_one_call_is_left_and_rings() {
    let _device = crate::test_device::share().await;
    // 0: the first's offer reaches the second; 1: the second's the first; 2 and 3: what
    // either has said so far reaches the other.
    let two = Two::new().await;
    for order in permutations(&[0, 0, 1, 1, 2, 3]) {
        let (from_first, from_second) = (two.calls(true).await, two.calls(false).await);
        observed::take();
        for step in &order {
            match step {
                0 => two.hears(false, &from_first).await,
                1 => two.hears(true, &from_second).await,
                2 => drop(deliver_controls(two.first(), two.second()).await),
                _ => drop(deliver_controls(two.second(), two.first()).await),
            }
        }
        two.settle().await;
        two.only_the_firsts_call_rings(&format!("{order:?}")).await;
        let said = observed::take();
        assert!(
            !said.iter().any(|e| e.contains("no_answer")
                || e.contains(r#""ended""#)
                || e.contains(r#""missed""#)),
            "{order:?}: {said:?}"
        );
        two.afresh().await;
    }
}

/// The call that is left is answered like any other, and nothing of the other one is in its way.
#[tokio::test]
async fn the_call_that_is_left_can_be_answered() {
    let _device = crate::test_device::share().await;
    let two = Two::new().await;
    let (from_first, from_second) = (two.calls(true).await, two.calls(false).await);
    two.hears(false, &from_first).await;
    // Before the second's words, or its offer, have reached the first.
    call_accept_inner(&two.second().inner).await.unwrap();
    for envelope in two.second().controls().await {
        if let Some(event) = two.first().open(&envelope).await {
            handle_call_signal(&two.first().inner, &two.first().client, event).await;
        }
    }
    {
        let s = two.first().inner.lock().await;
        let arbiter = s.call.as_ref().unwrap().answer_arbiter.as_ref().unwrap();
        assert!(arbiter.winner().is_some(), "the answer was not taken");
    }
    // The second's offer, late: withdrawn already, and no missed call.
    two.hears(true, &from_second).await;
    let s = two.first().inner.lock().await;
    assert!(s.call.is_some() && s.incoming.is_none() && s.busy_rings.is_empty());
    drop(s);
    two.nothing_written("answered").await;
}

/// The offer of the call that lost arrives when the other one is answered already, and the word
/// that it is over after that: it neither rings nor is missed. One that is not withdrawn is a
/// call that came while we were in one, as ever.
#[tokio::test]
async fn the_lost_calls_offer_arriving_into_the_answered_call_leaves_nothing() {
    let _device = crate::test_device::share().await;
    for (reason, line) in [
        (CallTerminalReason::Busy, None),
        (CallTerminalReason::CallerCancelled, Some("📞 Missed call")),
    ] {
        let two = Two::new().await;
        let (_, from_second) = (two.calls(true).await, two.calls(false).await);
        {
            let mut s = two.first().inner.lock().await;
            let call = s.call.as_mut().unwrap();
            call.connected
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        two.hears(true, &from_second).await;
        assert!(!rings(two.first()).await);
        two.nothing_written("not known yet").await;
        let InboundEvent::CallOfferedV2 {
            sender_identity_key,
            sender_username,
            call_instance_id,
            offer_id,
            ..
        } = from_second
        else {
            unreachable!()
        };
        let over = InboundEvent::CallTerminalV2 {
            sender_identity_key,
            sender_username,
            call_instance_id,
            offer_id,
            reason,
            actor_device_id: "0".into(),
            expires_at: now_secs() + CALL_SIGNAL_TTL_SECS,
        };
        two.hears(true, &over).await;
        let s = two.first().inner.lock().await;
        assert!(s.busy_rings.is_empty() && s.call.is_some());
        drop(s);
        let line: Vec<&str> = line.into_iter().collect();
        assert_eq!(chips(two.first(), two.second()).await, line, "{reason:?}");
    }
}

/// A peer from before the rule never gives its call up, so ours always goes, whatever the keys.
#[tokio::test]
async fn towards_an_older_peer_our_call_goes_and_theirs_rings() {
    let _device = crate::test_device::share().await;
    for first in [true, false] {
        let two = Two::new().await;
        let (_, theirs) = (two.calls(first).await, two.calls(!first).await);
        two.hears(first, &from_before(theirs)).await;
        let us = if first { two.first() } else { two.second() };
        let s = us.inner.lock().await;
        assert!(s.call.is_none() && s.incoming.is_some() && s.held_offers.is_empty());
        drop(s);
        two.nothing_written("ours went").await;
        two.end().await;
    }
}

/// The button was pressed, and no offer has left yet: whoever's key is smaller, their call
/// rings and ours is never placed. The line is free at once: the ring can be answered.
#[tokio::test]
async fn a_call_not_offered_yet_gives_way() {
    let _device = crate::test_device::share().await;
    let two = Two::new().await;
    let from_second = two.calls(false).await;
    let us = two.first();
    let slot = CallSlot::reserve_for(&us.inner, two.pair.peer_name)
        .await
        .unwrap();
    two.hears(true, &from_second).await;
    {
        let s = us.inner.lock().await;
        assert!(s.incoming.is_some() && s.dialing.is_none() && !s.call_setup);
        assert!(!slot.held(&s), "the start goes on");
    }
    assert!(us.controls().await.is_empty(), "nobody to tell");
    call_accept_inner(&us.inner).await.expect("answered");
    // The start's end leaves the call that has the line now alone.
    assert!(!slot.release().await);
    assert!(us.inner.lock().await.claiming.is_some());
}

/// Pressed for somebody else, the call is not given up: theirs came while we were busy.
#[tokio::test]
async fn a_call_to_somebody_else_does_not_give_way() {
    let _device = crate::test_device::share().await;
    let two = Two::new().await;
    let from_second = two.calls(false).await;
    let us = two.first();
    let slot = CallSlot::reserve_for(&us.inner, "alice").await.unwrap();
    two.hears(true, &from_second).await;
    assert!(!rings(us).await);
    assert_eq!(chips(us, two.second()).await, ["📞 Missed call"]);
    assert!(slot.release().await);
}

/// The offers are out and the room is still being joined (`start::bring_up`): the call gives way
/// there too, and the start finds its call over.
async fn being_brought_up(two: &Two) -> (CallSlot, String) {
    let us = two.second();
    let slot = CallSlot::reserve_for(&us.inner, two.pair.owner_name)
        .await
        .unwrap();
    two.calls(false).await;
    let mut s = us.inner.lock().await;
    let call = s.call.take().unwrap();
    s.outgoing_setup = Some(OutgoingSetup {
        call_instance_id: call.call_instance_id.clone(),
        offer_id: call.offer_id.clone(),
        ring_handle: call.ring_handle.clone(),
        peer_username: call.peer_username.clone(),
        peer_key: call.peer_key.clone(),
        claims: Vec::new(),
        busy: Vec::new(),
    });
    (slot, call.call_instance_id.clone())
}

#[tokio::test]
async fn a_call_whose_room_is_not_up_yet_gives_way() {
    let _device = crate::test_device::share().await;
    let two = Two::new().await;
    let (slot, instance) = being_brought_up(&two).await;
    let from_first = two.calls(true).await;
    two.hears(false, &from_first).await;
    let us = two.second();
    assert!(rings(us).await);
    assert!(call_still_live(&*us.inner.lock().await, &us.client, &instance).is_err());
    assert_eq!(
        deliver_controls(us, two.first()).await,
        [CallTerminalReason::Busy]
    );
    assert!(!slot.release().await);
    two.nothing_written("gave way").await;
    two.end().await;
}

/// Hung up while the room is being joined: over at both ends at once, and the line is free.
#[tokio::test]
async fn hanging_up_a_call_being_set_up_ends_it() {
    let _device = crate::test_device::share().await;
    let two = Two::new().await;
    let us = two.second();
    // Nothing offered yet: nothing to tell, and nothing to write down.
    let slot = CallSlot::reserve_for(&us.inner, two.pair.owner_name)
        .await
        .unwrap();
    call_hangup_inner(&us.inner).await.unwrap();
    assert!(call_slot_free(&*us.inner.lock().await));
    assert!(us.controls().await.is_empty());
    let next = CallSlot::reserve(&us.inner)
        .await
        .expect("the line is free");
    assert!(!slot.release().await);
    assert!(!call_slot_free(&*us.inner.lock().await), "not its to give");
    assert!(next.release().await);
    two.nothing_written("never offered").await;
    // Offered.
    let (slot, instance) = being_brought_up(&two).await;
    call_hangup_inner(&us.inner).await.unwrap();
    assert!(call_still_live(&*us.inner.lock().await, &us.client, &instance).is_err());
    assert_eq!(
        deliver_controls(us, two.first()).await,
        [CallTerminalReason::CallerCancelled]
    );
    assert!(!slot.release().await);
    assert_eq!(chips(us, two.first()).await, ["📞 Unanswered call"]);
}

/// The second turns our call down and calls back at once, and its new call overtakes its word:
/// held as if it crossed ours, it rings once ours is over.
#[tokio::test]
async fn a_held_call_rings_when_ours_is_turned_down() {
    let _device = crate::test_device::share().await;
    let two = Two::new().await;
    let from_first = two.calls(true).await;
    two.hears(false, &from_first).await;
    call_decline_inner(&two.second().inner).await.unwrap();
    let calls_back = two.calls(false).await;
    two.hears(true, &calls_back).await;
    assert!(!rings(two.first()).await, "over our own ringing call");
    assert_eq!(two.first().inner.lock().await.held_offers.len(), 1);
    assert_eq!(
        deliver_controls(two.second(), two.first()).await,
        [CallTerminalReason::DeclinedHere]
    );
    comes_to_ring(two.first()).await;
    assert!(two.second().inner.lock().await.call.is_some());
    two.end().await;
}

/// Our call is hung up while theirs is held: theirs rings if they have not given it up, and
/// does not if they have.
#[tokio::test]
async fn a_held_call_rings_when_we_hang_up_unless_it_was_withdrawn() {
    let _device = crate::test_device::share().await;
    for withdrawn in [false, true] {
        let two = Two::new().await;
        let (from_first, from_second) = (two.calls(true).await, two.calls(false).await);
        two.hears(true, &from_second).await;
        if withdrawn {
            two.hears(false, &from_first).await;
            deliver_controls(two.second(), two.first()).await;
        }
        call_hangup_inner(&two.first().inner).await.unwrap();
        if withdrawn {
            tokio::time::sleep(Duration::from_millis(600)).await;
            assert!(!rings(two.first()).await, "withdrawn, and rang");
            deliver_controls(two.first(), two.second()).await;
            assert!(!rings(two.second()).await, "hung up, and rings on");
            assert_eq!(chips(two.second(), two.first()).await, ["📞 Missed call"]);
        } else {
            comes_to_ring(two.first()).await;
        }
        assert_eq!(
            chips(two.first(), two.second()).await,
            ["📞 Unanswered call"]
        );
        two.end().await;
    }
}

/// A held call dealt with by another of our devices, or gone with a lock, never rings here.
#[tokio::test]
async fn a_held_call_dealt_with_elsewhere_is_let_go() {
    let _device = crate::test_device::share().await;
    let two = Two::new().await;
    let (_, from_second) = (two.calls(true).await, two.calls(false).await);
    two.hears(true, &from_second).await;
    let InboundEvent::CallOfferedV2 {
        call_instance_id,
        offer_id,
        ..
    } = &from_second
    else {
        unreachable!()
    };
    {
        let mut s = two.first().inner.lock().await;
        let device = |id: &str, key: &str| client_core::history::RosterDevice {
            device_id: id.into(),
            identity_key: key.into(),
            signing_key: String::new(),
        };
        let devices = vec![
            device("0", &two.first().key),
            device(&"aa".repeat(16), "sib"),
        ];
        s.history
            .pin_roster(two.pair.owner_name, 1, 1, &two.first().key, devices)
            .unwrap();
    }
    let event = InboundEvent::SelfCallTerminalV2 {
        sender_identity_key: "sib".into(),
        call_instance_id: call_instance_id.clone(),
        offer_id: offer_id.clone(),
        reason: CallTerminalReason::DeclinedElsewhere,
        actor_device_id: "aa".repeat(16),
        expires_at: now_secs() + CALL_SIGNAL_TTL_SECS,
    };
    handle_self_call_terminal(&two.first().inner, event).await;
    assert!(two.first().inner.lock().await.held_offers.is_empty());
}

/// Our other device rings for their call when they give it up: it stops, and it was not missed —
/// no chat line, no notification. (Any other end of a caller's still is.)
#[tokio::test]
async fn a_ring_the_caller_gave_up_for_our_own_call_is_not_missed() {
    let _device = crate::test_device::share().await;
    for (reason, missed) in [
        (CallTerminalReason::Busy, false),
        (CallTerminalReason::CallerCancelled, true),
    ] {
        let two = Two::new().await;
        let from_second = two.calls(false).await;
        two.hears(true, &from_second).await;
        let mut s = two.first().inner.lock().await;
        let ring = s.incoming.as_ref().expect("rings");
        let (call, handle) = (ring.call_instance_id.clone(), ring.ring_handle.clone());
        end_local_call_state(&mut s, &call, reason);
        assert!(s.incoming.is_none());
        drop(s);
        let posted = format!("missed {handle}: {}", two.pair.peer_name);
        assert_eq!(notifier::cancelled::contains(&posted), missed, "{reason:?}");
        assert_eq!(
            chips(two.first(), two.second()).await.len(),
            usize::from(missed)
        );
    }
}

/// A call placed from a linked device is written into the thread with the person, not into one
/// under that device's key that nobody can open.
#[tokio::test]
async fn a_call_from_a_linked_device_is_in_the_persons_thread() {
    let _device = crate::test_device::share().await;
    let two = Two::new().await;
    let (us, them) = (two.first(), two.second());
    let mut s = us.inner.lock().await;
    let device = |id: &str, key: &str| client_core::history::RosterDevice {
        device_id: id.into(),
        identity_key: key.into(),
        signing_key: String::new(),
    };
    let linked = random_call_id();
    let devices = vec![device("0", &them.key), device(&linked, "their laptop")];
    s.history
        .pin_roster(two.pair.peer_name, 1, 1, &them.key, devices)
        .unwrap();
    let ring = PendingOffer {
        call_instance_id: random_call_id(),
        offer_id: random_call_id(),
        ring_handle: random_call_id(),
        call_id: "room".into(),
        key_b64: String::new(),
        username: two.pair.peer_name.into(),
        peer_key: "their laptop".into(),
        caller_device_id: linked,
        caller_reply_to_mailbox: "b".repeat(64),
        expires_at: now_secs() + 60,
        caps: Vec::new(),
    };
    // Missed.
    let call = ring.call_instance_id.clone();
    s.incoming = Some(ring);
    end_local_call_state(&mut s, &call, CallTerminalReason::CallerCancelled);
    // Answered, and over.
    let mut answered = crate::call::system::tests::a_call(&random_call_id(), "room");
    answered.peer_key = "their laptop".into();
    answered.caller = false;
    answered.clock = CallClock::connected_for(65);
    let call = answered.call_instance_id.clone();
    s.call = Some(answered);
    end_local_call_state(&mut s, &call, CallTerminalReason::CallerCancelled);
    assert!(s.history.messages("their laptop").is_empty());
    drop(s);
    assert_eq!(chips(us, them).await, ["📞 Missed call", "📞 Call · 1:05"]);
}

/// Ended from the system's own surfaces while it is being set up: over at both ends, and the
/// page hears of it. A system that would not take the call ends nothing.
#[tokio::test]
async fn the_systems_end_reaches_a_call_being_set_up() {
    let _device = crate::test_device::share().await;
    let two = Two::new().await;
    let us = two.second();
    let (slot, _) = being_brought_up(&two).await;
    let ring = {
        let s = us.inner.lock().await;
        s.outgoing_setup.as_ref().unwrap().ring_handle.clone()
    };
    eng().start_system_call(&ring, two.pair.owner_name, false, false);
    observed::take();
    let refused = format!(r#"{{"ring":"{ring}","event":"error","op":"add"}}"#);
    handle_telecom_event(&us.inner, &refused).await;
    assert!(slot.held(&*us.inner.lock().await), "refused, not ended");
    let end = format!(r#"{{"ring":"{ring}","event":"disconnect"}}"#);
    handle_telecom_event(&us.inner, &end).await;
    assert!(!slot.release().await);
    let said = observed::take();
    assert!(
        said.iter().any(|e| e.contains(r#""kind":"ended""#)),
        "{said:?}"
    );
    assert_eq!(
        deliver_controls(us, two.first()).await,
        [CallTerminalReason::CallerCancelled]
    );
}

/// Our offers were turned away for rate while theirs was held: ours is not ringing any more, and
/// theirs does.
#[tokio::test]
async fn a_held_call_rings_while_ours_waits_for_the_relay() {
    let _device = crate::test_device::share().await;
    let two = Two::new().await;
    let us = two.first();
    let slot = CallSlot::reserve_for(&us.inner, two.pair.peer_name)
        .await
        .unwrap();
    let (_, from_second) = (two.calls(true).await, two.calls(false).await);
    two.hears(true, &from_second).await;
    assert_eq!(us.inner.lock().await.held_offers.len(), 1);
    us.inner.lock().await.call = None;
    comes_to_ring(us).await;
    assert!(!slot.release().await, "ours goes on");
    two.end().await;
}

/// Every device we ring is in another call: ours is over, for the system as well — a call it
/// went on showing would keep the phone's audio and stand in the way of the next one.
#[tokio::test]
async fn a_call_everybody_is_busy_for_is_over_for_the_system_too() {
    let two = Two::new().await;
    two.calls(true).await;
    let (call_instance_id, offer_id, ring) = {
        let s = two.first().inner.lock().await;
        let call = s.call.as_ref().expect("rings out");
        assert_eq!(call.ring_fanout, 1);
        let ring = call.ring_handle.clone();
        (call.call_instance_id.clone(), call.offer_id.clone(), ring)
    };
    eng().start_system_call(&ring, two.pair.peer_name, false, false);
    assert!(eng().system_calls().contains(&ring));
    observed::take();
    let busy = InboundEvent::CallBusyV2 {
        sender_identity_key: two.second().key.clone(),
        call_instance_id: call_instance_id.clone(),
        offer_id: offer_id.clone(),
        device_id: client_core::PRIMARY_DEVICE_ID.into(),
        expires_at: now_secs() + CALL_SIGNAL_TTL_SECS,
    };
    two.hears(true, &busy).await;
    assert!(two.first().inner.lock().await.call.is_none());
    assert!(
        !eng().system_calls().contains(&ring),
        "the system's goes on"
    );
    let told = r#"emit call {"kind":"no_answer"}"#;
    assert!(observed::take().iter().any(|e| e == told));
    assert_eq!(
        chips(two.first(), two.second()).await,
        ["📞 Unanswered call"]
    );
}

/// The callee says busy before our room is up, the relay being quicker than a microphone: heard
/// when it is, instead of a ring at nobody for as long as a ring lasts.
#[tokio::test]
async fn busy_said_before_our_room_is_up_ends_the_call_once_it_is() {
    let _device = crate::test_device::share().await;
    let two = Two::new().await;
    two.calls(true).await;
    let us = two.first();
    let call = us.inner.lock().await.call.take().expect("rings out");
    let ids = (call.call_instance_id.clone(), call.offer_id.clone());
    let setup = |call: &CallCtl| OutgoingSetup {
        call_instance_id: call.call_instance_id.clone(),
        offer_id: call.offer_id.clone(),
        ring_handle: call.ring_handle.clone(),
        peer_username: call.peer_username.clone(),
        peer_key: call.peer_key.clone(),
        claims: Vec::new(),
        busy: Vec::new(),
    };
    us.inner.lock().await.outgoing_setup = Some(setup(&call));
    let busy = |instance: &str, key: &str| InboundEvent::CallBusyV2 {
        sender_identity_key: key.into(),
        call_instance_id: instance.into(),
        offer_id: ids.1.clone(),
        device_id: client_core::PRIMARY_DEVICE_ID.into(),
        expires_at: now_secs() + CALL_SIGNAL_TTL_SECS,
    };
    let held = |s: &Session| s.outgoing_setup.as_ref().map(|o| o.busy.len());
    // Of another call: not held. Somebody else's word: held, and refused when it is looked at.
    two.hears(true, &busy(&random_call_id(), &two.second().key))
        .await;
    assert_eq!(held(&*us.inner.lock().await), Some(0));
    two.hears(true, &busy(&ids.0, "somebody")).await;
    us.inner.lock().await.call = Some(call);
    crate::call::claim::replay_buffered_claims(&us.inner, &us.client).await;
    assert!(us.inner.lock().await.call.is_some(), "not theirs to end");
    // The callee's.
    let call = us.inner.lock().await.call.take().unwrap();
    us.inner.lock().await.outgoing_setup = Some(setup(&call));
    two.hears(true, &busy(&ids.0, &two.second().key)).await;
    assert_eq!(held(&*us.inner.lock().await), Some(1));
    us.inner.lock().await.call = Some(call);
    observed::take();
    crate::call::claim::replay_buffered_claims(&us.inner, &us.client).await;
    assert!(us.inner.lock().await.call.is_none(), "rings on at nobody");
    let told = r#"emit call {"kind":"no_answer"}"#;
    assert!(observed::take().iter().any(|e| e == told));
    assert_eq!(chips(us, two.second()).await, ["📞 Unanswered call"]);
}

/// The second calls us while we ring them, and is never heard of again: not from a call that rings
/// here, but it was one all the same.
#[tokio::test]
async fn a_held_call_whose_caller_vanishes_is_missed() {
    let _device = crate::test_device::share().await;
    let two = Two::new().await;
    two.calls(true).await;
    let from_second = two.calls_with(false, 2).await;
    two.hears(true, &from_second).await;
    let us = two.first();
    assert_eq!(us.inner.lock().await.held_offers.len(), 1);
    let give_up = tokio::time::Instant::now() + Duration::from_secs(20);
    while chips(us, two.second()).await.is_empty() {
        assert!(tokio::time::Instant::now() < give_up, "left without a word");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(chips(us, two.second()).await, ["📞 Missed call"]);
    let s = us.inner.lock().await;
    assert!(s.call.is_some(), "ours rings on");
    assert!(s.incoming.is_none() && s.held_offers.is_empty() && s.busy_rings.is_empty());
}

/// Locked while their call was held behind ours: ours is hung up, and theirs waits for its outcome
/// as a ring the lock ended does. It does not ring into the lock.
#[tokio::test]
async fn a_held_call_is_kept_at_a_lock() {
    let _device = crate::test_device::take().await;
    let two = Two::new().await;
    let us = two.first();
    load_call_store(&mut *us.inner.lock().await);
    two.calls(true).await;
    let from_second = two.calls(false).await;
    two.hears(true, &from_second).await;
    observed::take();
    do_lock(&us.inner).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let said = observed::take();
    assert!(!said.iter().any(|e| e.contains("incoming")), "{said:?}");
    let s = us.inner.lock().await;
    assert!(s.incoming.is_none() && s.held_offers.is_empty());
    let kept: Vec<_> = s.call_store.kept.iter().map(|r| &r.from).collect();
    assert_eq!(kept, [two.pair.peer_name]);
}

/// The second moved their account to another device, and we have not accepted that key yet: here
/// they go by the old one. Both ends keep the same call all the same — also with one that
/// compares accounts, by the key it goes by itself.
#[tokio::test]
async fn a_key_we_have_not_accepted_yet_does_not_lose_both_calls() {
    let _device = crate::test_device::share().await;
    // One that sorts before everybody's, and one after.
    for known_as in ["+", "zz"] {
        for older in [false, true] {
            let two = Two::new().await;
            {
                let mut s = two.first().inner.lock().await;
                let second = &two.second().key;
                let device = |id: &str, key: &str| client_core::history::RosterDevice {
                    device_id: id.into(),
                    identity_key: key.into(),
                    signing_key: format!("{key} signs"),
                };
                // Their account's key now is the device's that calls; the one we know them by
                // is a linked device's.
                let devices = vec![
                    device(client_core::PRIMARY_DEVICE_ID, second),
                    device(&"cc".repeat(16), known_as),
                ];
                let resolved = client_core::multidevice::ResolvedDevices {
                    primary_key: second.clone(),
                    roster_seq: Some(1),
                    devices: devices.clone(),
                    proven: Vec::new(),
                };
                let update = client_core::multidevice::RosterUpdate::Verified {
                    binding_seq: 1,
                    seq: 1,
                    primary_key: second.clone(),
                    devices,
                };
                let name = two.pair.peer_name;
                s.history.pin_contact(name, known_as, true);
                s.history.apply_resolved(name, &resolved, &update).unwrap();
                s.history.note_handed_on(known_as, second);
                assert_eq!(s.history.attribute_device(second), known_as);
            }
            let (from_first, mut from_second) = (two.calls(true).await, two.calls(false).await);
            if older {
                compares_accounts(&mut from_second);
            }
            two.hears(true, &from_second).await;
            {
                let s = two.first().inner.lock().await;
                assert_eq!(s.held_offers.len(), 1, "{known_as} {older}: ours went");
            }
            two.hears(false, &from_first).await;
            two.settle().await;
            let how = format!("known as {known_as}, older: {older}");
            assert!(two.first().inner.lock().await.call.is_some(), "{how}");
            assert!(rings(two.second()).await, "{how}");
            two.end().await;
        }
    }
}

/// The offer as 0.1.74 sends it.
fn compares_accounts(offer: &mut InboundEvent) {
    if let InboundEvent::CallOfferedV2 { caps, .. } = offer {
        caps.retain(|cap| cap != client_core::callglare::GLARE_DEVICES_CAP);
    }
}

/// It is our key that changed, and the other end, which compares accounts, has not accepted it: by
/// the old one theirs is the call to go, by the new one ours is. Both go; the one that rang here
/// for a moment was a call to us, and we say so.
#[tokio::test]
async fn when_both_calls_gave_way_theirs_was_missed() {
    let _device = crate::test_device::share().await;
    let two = Two::new().await;
    let us = two.first();
    us.inner.lock().await.history.set_self_primary_key("zz");
    let (_, mut from_second) = (two.calls(true).await, two.calls(false).await);
    compares_accounts(&mut from_second);
    two.hears(true, &from_second).await;
    assert!(rings(us).await && us.inner.lock().await.call.is_none());
    let InboundEvent::CallOfferedV2 {
        sender_identity_key,
        sender_username,
        call_instance_id,
        offer_id,
        ..
    } = from_second
    else {
        unreachable!()
    };
    let gave_way = InboundEvent::CallTerminalV2 {
        sender_identity_key,
        sender_username,
        call_instance_id,
        offer_id,
        reason: CallTerminalReason::Busy,
        actor_device_id: "0".into(),
        expires_at: now_secs() + CALL_SIGNAL_TTL_SECS,
    };
    two.hears(true, &gave_way).await;
    assert!(!rings(us).await);
    assert_eq!(chips(us, two.second()).await, ["📞 Missed call"]);
}
