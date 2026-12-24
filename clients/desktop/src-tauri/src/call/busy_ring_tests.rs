//! A 1:1 call that rings while the callee is in another call (`busy_ring`): no ring, and the
//! trace a ring nobody answered leaves — unless another device of the callee's took it.
//!
//! Real handlers and real sealing on both ends (`group_test_mesh::real_pair`): the pair's
//! owner calls the peer, who is in a call with somebody else.

use std::time::Duration;

use client_core::callstate::{
    random_call_id, CallTerminalReason, CALL_RING_TIMEOUT_SECS, CALL_SIGNAL_TTL_SECS,
};

use super::group_test_mesh::{
    device, group, nothing_rang, offer, real_pair, ring_by, terminal, ticket, Device, Group, Pair,
    BOB, CAROL,
};
use super::ring_out_tests::{chips, deliver_controls, place_call};
use super::self_signal::handle_self_call_terminal;
use crate::engine::observed;
use crate::*;

const SIBLING: &str = "sibling-key";
const MISSED: [&str; 1] = ["📞 Missed call"];

/// The peer's other call, untouched by any of this.
const OTHER_ROOM: &str = "the other call's room";

struct Busy {
    pair: Pair,
    offer: client_core::Envelope,
}

impl Busy {
    fn caller(&self) -> &Device {
        &self.pair.owner
    }

    fn callee(&self) -> &Device {
        &self.pair.peer
    }

    /// The caller's offer arrives at the callee — twice, as the fan's copies do.
    async fn rings(&self) {
        let callee = self.callee();
        let event = callee.open(&self.offer).await.expect("the offer opens");
        handle_call_signal(&callee.inner, &callee.client, event.clone()).await;
        handle_call_signal(&callee.inner, &callee.client, event).await;
        let s = callee.inner.lock().await;
        assert!(s.incoming.is_none(), "it rings over a call");
        let call = s.call.as_ref().expect("the callee's own call");
        assert_eq!(call.call_id, OTHER_ROOM);
    }

    async fn missed(&self) -> Vec<String> {
        chips(self.callee(), self.caller()).await
    }

    /// Whether the callee still waits for the call's outcome.
    async fn settled(&self) -> bool {
        self.callee().inner.lock().await.busy_rings.is_empty()
    }

    /// The call as the caller has it.
    async fn ids(&self) -> (String, String) {
        let s = self.caller().inner.lock().await;
        let call = s.call.as_ref().expect("the caller rings");
        (call.call_instance_id.clone(), call.offer_id.clone())
    }

    /// Another of the callee's devices says how the call ended for the account.
    async fn sibling_says(&self, reason: CallTerminalReason) {
        let (call_instance_id, offer_id) = self.ids().await;
        let event = InboundEvent::SelfCallTerminalV2 {
            sender_identity_key: SIBLING.into(),
            call_instance_id,
            offer_id,
            reason,
            actor_device_id: "aa".repeat(16),
            expires_at: now_secs() + CALL_SIGNAL_TTL_SECS,
        };
        handle_self_call_terminal(&self.callee().inner, event).await;
    }
}

/// A call from the pair's owner to a peer who is in another call; `linked`: the peer has a
/// second device, which the caller rings too.
async fn busy(ring_left: u64, linked: bool) -> Busy {
    let pair = real_pair();
    let (offer, _, _) = place_call(&pair, ring_left).await;
    {
        let mut s = pair.peer.inner.lock().await;
        s.call = Some(crate::call::system::tests::a_call(
            &random_call_id(),
            OTHER_ROOM,
        ));
        s.history.set_self_primary_key(&pair.peer.key);
        if linked {
            let device = |id: &str, key: &str| client_core::history::RosterDevice {
                device_id: id.into(),
                identity_key: key.into(),
                signing_key: String::new(),
            };
            s.multi_device = true;
            let devices = vec![
                device(client_core::PRIMARY_DEVICE_ID, &pair.peer.key),
                device(&"aa".repeat(16), SIBLING),
            ];
            s.history
                .pin_roster(pair.peer_name, 1, 1, &pair.peer.key, devices)
                .unwrap();
        }
    }
    Busy { pair, offer }
}

/// The callee has no other device: missed as soon as it says busy — the chat line and the
/// notification, no ring, its own call and page untouched. The caller hears busy and stops,
/// as before.
#[tokio::test]
async fn a_call_during_another_is_a_missed_call() {
    let _device = crate::test_device::share().await;
    let b = busy(CALL_RING_TIMEOUT_SECS, false).await;
    observed::take();
    b.rings().await;
    assert_eq!(b.missed().await, MISSED);
    let said = observed::take();
    assert!(
        !said.iter().any(|e| e.contains(r#""kind""#)),
        "the page was told of a ring it never showed: {said:?}"
    );
    // What the caller sees: "No answer", and its own chat line.
    assert!(deliver_controls(b.callee(), b.caller()).await.is_empty());
    assert!(
        b.caller().inner.lock().await.call.is_none(),
        "still ringing"
    );
    assert_eq!(chips(b.caller(), b.callee()).await, ["📞 Unanswered call"]);
    let said = observed::take();
    assert!(
        said.iter().any(|e| e.contains(r#""kind":"no_answer""#)),
        "{said:?}"
    );
}

/// The callee's other device rings on: answered (or declined) there, it was not missed here,
/// then or when the ring's time is up.
#[tokio::test]
async fn a_call_another_device_took_is_not_missed() {
    let _device = crate::test_device::share().await;
    for reason in [
        CallTerminalReason::AnsweredElsewhere,
        CallTerminalReason::DeclinedElsewhere,
    ] {
        let b = busy(2, true).await;
        b.rings().await;
        assert!(b.missed().await.is_empty(), "missed while it still rings");
        b.sibling_says(reason).await;
        assert!(b.settled().await);
        assert!(b.missed().await.is_empty(), "{reason:?}");
    }
}

/// Answered on the other device in the ring's last moment: the caller names the winner as it
/// takes the answer, the other device speaks only once it is in the call, seconds after the
/// ring's end.
#[tokio::test]
async fn a_call_another_device_took_at_the_last_moment_is_not_missed() {
    let _device = crate::test_device::share().await;
    // Only the other device's word, late.
    let b = busy(2, true).await;
    b.rings().await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert!(b.missed().await.is_empty(), "missed while it was answered");
    b.sibling_says(CallTerminalReason::AnsweredElsewhere).await;
    assert!(b.settled().await);
    assert!(b.missed().await.is_empty());
    // The caller's word: only from the device that called, for this call.
    let b = busy(CALL_RING_TIMEOUT_SECS, true).await;
    b.rings().await;
    let (call_instance_id, offer_id) = b.ids().await;
    for (from, settles) in [("somebody else's key", false), (&*b.caller().key, true)] {
        let event = InboundEvent::CallWinnerV2 {
            sender_identity_key: from.into(),
            call_instance_id: call_instance_id.clone(),
            offer_id: offer_id.clone(),
            claim_nonce: random_call_id(),
            winner_device_id: "aa".repeat(16),
            expires_at: now_secs() + CALL_SIGNAL_TTL_SECS,
        };
        handle_call_signal(&b.callee().inner, &b.callee().client, event).await;
        assert_eq!(b.settled().await, settles, "{from}");
        assert!(b.missed().await.is_empty());
    }
}

/// Nobody takes it: missed when the caller gives up, once.
#[tokio::test]
async fn a_call_nobody_took_is_missed_when_the_caller_gives_up() {
    let _device = crate::test_device::share().await;
    let b = busy(3, true).await;
    b.rings().await;
    let handle = b.callee().inner.lock().await.busy_rings[0]
        .ring_handle
        .clone();
    call_hangup_inner(&b.caller().inner).await.unwrap();
    assert_eq!(
        deliver_controls(b.caller(), b.callee()).await,
        vec![CallTerminalReason::CallerCancelled]
    );
    assert_eq!(b.missed().await, MISSED);
    // The notification, under the caller's name.
    let posted = format!("missed {handle}: {}", b.pair.owner_name);
    assert!(notifier::cancelled::contains(&posted), "{posted}");
    // The timer finds nothing left to write.
    tokio::time::sleep(Duration::from_secs(12)).await;
    assert_eq!(b.missed().await, MISSED, "written down twice");
}

/// Nobody takes it and nobody says so: missed when the ring's time is up.
#[tokio::test]
async fn a_call_nobody_took_is_missed_when_the_ring_runs_out() {
    let _device = crate::test_device::share().await;
    let b = busy(2, true).await;
    b.rings().await;
    assert!(b.missed().await.is_empty(), "missed while it still rings");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(40);
    while b.missed().await.is_empty() {
        assert!(tokio::time::Instant::now() < deadline, "never missed");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(b.missed().await, MISSED);
}

/// A blocked caller leaves no trace, as ever.
#[tokio::test]
async fn a_blocked_callers_call_leaves_nothing() {
    let _device = crate::test_device::share().await;
    let b = busy(CALL_RING_TIMEOUT_SECS, false).await;
    {
        let mut s = b.callee().inner.lock().await;
        let name = b.pair.owner_name;
        assert!(s.history.with_contact_mut(name, |c| c.blocked = true));
    }
    b.rings().await;
    assert!(b.missed().await.is_empty());
}

// ── A group's ring ──────────────────────────────────────────────────────────────────

/// Bob in a 1:1 call when Alice rings the group; `linked`: Bob has a second device.
async fn busy_member(ring_left: u64, linked: bool) -> (Group, Device) {
    let g = group(ring_left);
    let bob = device(&g, "bob", BOB);
    {
        let mut s = bob.inner.lock().await;
        let call = crate::call::system::tests::a_call(&random_call_id(), OTHER_ROOM);
        s.call = Some(call);
        s.history.set_self_primary_key(BOB);
        if linked {
            let device = |id: &str, key: &str| client_core::history::RosterDevice {
                device_id: id.into(),
                identity_key: key.into(),
                signing_key: String::new(),
            };
            s.multi_device = true;
            let devices = vec![device("0", BOB), device(&"aa".repeat(16), SIBLING)];
            s.history.pin_roster("bob", 1, 1, BOB, devices).unwrap();
        }
    }
    (g, bob)
}

async fn alice_rings(g: &Group, bob: &Device) {
    bob.deliver(offer(
        &g.group_id,
        &g.ring,
        "alice",
        &g.alice_key,
        &ticket(),
    ))
    .await;
}

async fn group_chips(g: &Group, at: &Device) -> Vec<String> {
    let s = at.inner.lock().await;
    let messages = &s.history.group(&g.group_id).unwrap().messages;
    messages
        .iter()
        .filter(|m| m.system && m.body.starts_with("📞"))
        .map(|m| m.body.clone())
        .collect()
}

const GROUP_MISSED: [&str; 1] = ["📞 Missed group call from alice"];

/// No other device: missed at once, once — also when a member who joined offers its leg — and
/// the group's button joins the call.
#[tokio::test]
async fn a_group_ring_during_a_call_is_a_missed_group_call() {
    let _device = crate::test_device::share().await;
    let (g, bob) = busy_member(CALL_RING_TIMEOUT_SECS, false).await;
    observed::take();
    alice_rings(&g, &bob).await;
    nothing_rang();
    assert_eq!(group_chips(&g, &bob).await, GROUP_MISSED);
    bob.deliver(offer(&g.group_id, &g.ring, "carol", CAROL, &ticket()))
        .await;
    assert_eq!(group_chips(&g, &bob).await, GROUP_MISSED);
    let s = bob.inner.lock().await;
    assert_eq!(s.call.as_ref().unwrap().call_id, OTHER_ROOM);
    let running = super::group_seen::running(&s, &g.group_id).expect("joinable");
    assert_eq!(running.call_instance, g.ring.call_instance);
    assert_eq!(running.present.len(), 2);
}

/// Another device of ours rings on: missed when the starter gives up, not when it was answered
/// or turned down there.
#[tokio::test]
async fn a_group_ring_another_device_may_take_waits_for_its_outcome() {
    let _device = crate::test_device::share().await;
    let (g, bob) = busy_member(CALL_RING_TIMEOUT_SECS, true).await;
    alice_rings(&g, &bob).await;
    assert!(group_chips(&g, &bob).await.is_empty(), "it still rings");
    let over = terminal(&g, &g.alice_key, CallTerminalReason::CallerCancelled);
    handle_call_signal(&bob.inner, &bob.client, over).await;
    assert_eq!(group_chips(&g, &bob).await, GROUP_MISSED);
    assert!(super::group_seen::running(&*bob.inner.lock().await, &g.group_id).is_none());
    for (reason, joinable) in [
        (CallTerminalReason::AnsweredElsewhere, true),
        (CallTerminalReason::DeclinedElsewhere, true),
    ] {
        let (g, bob) = busy_member(CALL_RING_TIMEOUT_SECS, true).await;
        alice_rings(&g, &bob).await;
        let event = InboundEvent::SelfCallTerminalV2 {
            sender_identity_key: SIBLING.into(),
            call_instance_id: g.ring.call_instance.clone(),
            offer_id: g.ring.ring_id.clone(),
            reason,
            actor_device_id: "aa".repeat(16),
            expires_at: now_secs() + CALL_SIGNAL_TTL_SECS,
        };
        handle_self_call_terminal(&bob.inner, event).await;
        let s = bob.inner.lock().await;
        assert!(s.busy_group_rings.is_empty());
        let running = super::group_seen::running(&s, &g.group_id).is_some();
        assert_eq!(running, joinable, "{reason:?}");
        drop(s);
        assert!(group_chips(&g, &bob).await.is_empty(), "{reason:?}");
    }
}

/// In a call of the same group, whoever rings a new one is shown into it: nothing was missed.
/// Nor does a blocked member's ring leave anything.
#[tokio::test]
async fn a_group_ring_into_its_own_running_call_leaves_nothing() {
    let _device = crate::test_device::share().await;
    let (g, bob) = busy_member(CALL_RING_TIMEOUT_SECS, false).await;
    bob.inner.lock().await.call = None;
    bob.in_call(&g, &ring_by("carol", CAROL, 20)).await;
    alice_rings(&g, &bob).await;
    assert!(group_chips(&g, &bob).await.is_empty());
    let (g, bob) = busy_member(CALL_RING_TIMEOUT_SECS, false).await;
    {
        let mut s = bob.inner.lock().await;
        assert!(s.history.with_contact_mut("alice", |c| c.blocked = true));
    }
    alice_rings(&g, &bob).await;
    assert!(group_chips(&g, &bob).await.is_empty());
}

/// Told busy, and then our call ended and the ring came here after all (a member who joined
/// offers its leg): how it ends is that ring's to say, not the first word's, later.
#[tokio::test]
async fn a_group_ring_told_busy_that_rings_after_all_is_not_missed_twice() {
    let _device = crate::test_device::share().await;
    let (g, bob) = busy_member(CALL_RING_TIMEOUT_SECS, true).await;
    alice_rings(&g, &bob).await;
    assert_eq!(bob.inner.lock().await.busy_group_rings.len(), 1);
    bob.inner.lock().await.call = None;
    bob.deliver(offer(&g.group_id, &g.ring, "carol", CAROL, &ticket()))
        .await;
    {
        let s = bob.inner.lock().await;
        assert!(s.group_incoming.is_some() && s.busy_group_rings.is_empty());
    }
    group_call_decline_inner(&bob.inner).await.unwrap();
    assert_eq!(group_chips(&g, &bob).await, ["📞 Declined group call"]);
    // In the group's call by its button when the time is up.
    let (g, bob) = busy_member(CALL_RING_TIMEOUT_SECS, true).await;
    alice_rings(&g, &bob).await;
    bob.inner.lock().await.call = None;
    bob.in_call(&g, &g.ring).await;
    let mut s = bob.inner.lock().await;
    super::busy_ring::over(&mut s, &g.ring.call_instance, CallTerminalReason::Expired);
    assert!(s.busy_group_rings.is_empty());
    drop(s);
    assert!(group_chips(&g, &bob).await.is_empty());
}

/// Two members start a call of the group at the same moment while this device is in another call:
/// one missed call, whichever of the two goes on.
#[tokio::test]
async fn two_group_rings_at_once_during_a_call_are_one_missed_call() {
    let _device = crate::test_device::share().await;
    for linked in [false, true] {
        let (g, bob) = busy_member(CALL_RING_TIMEOUT_SECS, linked).await;
        alice_rings(&g, &bob).await;
        let carols = ring_by("carol", CAROL, CALL_RING_TIMEOUT_SECS);
        bob.deliver(offer(&g.group_id, &carols, "carol", CAROL, &ticket()))
            .await;
        if linked {
            // Alice's went to Carol's.
            let mut event = terminal(&g, &g.alice_key, CallTerminalReason::CallerCancelled);
            if let InboundEvent::GroupCallTerminalV2 { moved_to, .. } = &mut event {
                moved_to.clone_from(&carols.call_instance);
            }
            handle_call_signal(&bob.inner, &bob.client, event).await;
            assert_eq!(group_chips(&g, &bob).await, Vec::<String>::new());
            let mut s = bob.inner.lock().await;
            super::busy_ring::over(&mut s, &carols.call_instance, CallTerminalReason::Expired);
        }
        let from = if linked { "carol" } else { "alice" };
        let chips = group_chips(&g, &bob).await;
        assert_eq!(chips, [format!("📞 Missed group call from {from}")]);
    }
}
