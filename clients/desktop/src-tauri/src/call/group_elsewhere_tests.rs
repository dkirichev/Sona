//! A call is of one group: an offer that has its numbers under another group is not for it
//! (`group_offer`), whoever is a member there.

use super::group_test_mesh::*;
use crate::*;
use client_core::callstate::CALL_RING_TIMEOUT_SECS;

/// Sorts before Bob, so the room is theirs to give, as Dave's would be.
const EVE: &str = "a-key-eve";

/// A second group Bob is in, with Eve, who is not in the first; and whoever `also` is.
async fn another_group(bob: &Device, also: &[(&str, &str)]) -> super::group_test_mesh::Group {
    let mallory = account("mallory");
    let members = [&[("bob", BOB), ("eve", EVE)], also].concat();
    let g = group_with(&mallory, &members, CALL_RING_TIMEOUT_SECS);
    let mut s = bob.inner.lock().await;
    assert!(matches!(
        s.history.adopt_group_epoch(&g.epoch),
        client_core::GroupEpochOutcome::Created
    ));
    g
}

#[tokio::test]
async fn nobody_gets_into_a_running_call_by_way_of_another_group() {
    let g = group(CALL_RING_TIMEOUT_SECS);
    let bob = device(&g, "bob", BOB);
    let alice = [("alice", g.alice_key.as_str())];
    for also in [&[][..], &alice] {
        let theirs = another_group(&bob, also).await;
        bob.in_call(&g, &g.ring).await;
        let at = now_secs();
        for resume in [true, false] {
            let (id, room) = (&theirs.group_id, ticket());
            bob.deliver(offer_at(id, &g.ring, "eve", EVE, &room, at, resume))
                .await;
            // (With the ring's own times, too.)
            bob.deliver(offer(id, &g.ring, "eve", EVE, &ticket())).await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert!(bob.asked.rooms.lock().unwrap().is_empty(), "Eve's room");
        let s = bob.inner.lock().await;
        let call = s.group_call.as_ref().unwrap();
        assert!(!call.legs_added.contains(EVE) && !call.caps_seen.contains_key(EVE));
        drop(s);
        // One of the call's own group is taken up as ever.
        let room = ticket();
        let ours = offer_at(&g.group_id, &g.ring, "dave", DAVE, &room, at, true);
        bob.deliver(ours).await;
        assert_eq!(bob.rooms(1).await, [room.0]);
        bob.asked.rooms.lock().unwrap().clear();
    }
}

#[tokio::test]
async fn nor_into_one_that_rings_or_is_being_answered() {
    let _device = crate::test_device::take().await;
    let g = group(CALL_RING_TIMEOUT_SECS);
    let bob = device(&g, "bob", BOB);
    let theirs = another_group(&bob, &[("alice", g.alice_key.as_str())]).await;
    bob.rung(&g, &ticket()).await;
    let eve = || offer(&theirs.group_id, &g.ring, "eve", EVE, &ticket());
    let dave = |room: &Ticket| offer(&g.group_id, &g.ring, "dave", DAVE, room);
    bob.deliver(eve()).await;
    bob.deliver(dave(&ticket())).await;
    {
        let s = bob.inner.lock().await;
        let ring = s.group_incoming.as_ref().unwrap();
        assert!(ring.offers.contains_key(DAVE) && !ring.offers.contains_key(EVE));
    }
    bob.answered().await;
    bob.deliver(eve()).await;
    let s = bob.inner.lock().await;
    let claim = s.group_claiming.as_ref().unwrap();
    assert!(claim.offer.offers.contains_key(DAVE) && !claim.offer.offers.contains_key(EVE));
}

/// "Our call is over", which one person says to another, with the numbers of a group's call: it is
/// not about that one, whoever says so, while it rings and while it runs.
#[tokio::test]
async fn what_ends_a_call_of_two_does_not_end_a_groups() {
    let _device = crate::test_device::take().await;
    let g = group(CALL_RING_TIMEOUT_SECS);
    let mut may_go_on = Vec::new();
    for told in [true, false] {
        for runs in [true, false] {
            let bob = device(&g, "bob", BOB);
            bob.inner
                .lock()
                .await
                .history
                .pin_contact("dave", DAVE, true);
            bob.rung(&g, &ticket()).await;
            if runs {
                bob.inner.lock().await.group_incoming = None;
                bob.in_call(&g, &g.ring).await;
            }
            if told {
                let over = InboundEvent::CallTerminalV2 {
                    sender_identity_key: DAVE.into(),
                    sender_username: "dave".into(),
                    call_instance_id: g.ring.call_instance.clone(),
                    offer_id: g.ring.ring_id.clone(),
                    reason: client_core::callstate::CallTerminalReason::CallerCancelled,
                    actor_device_id: client_core::PRIMARY_DEVICE_ID.into(),
                    expires_at: now_secs() + 30,
                };
                handle_call_signal(&bob.inner, &bob.client, over).await;
            }
            let mut s = bob.inner.lock().await;
            assert_eq!(
                (s.group_call.is_some(), s.group_incoming.is_some()),
                (runs, !runs)
            );
            let (call, ring) = (&g.ring.call_instance, &g.ring.ring_id);
            let active = client_core::callstate::CallPhase::Active;
            let registry = &mut s.calls().registry;
            may_go_on.push(format!(
                "{:?}",
                registry.transition(call, ring, active, now_secs())
            ));
        }
    }
    assert_eq!(may_go_on[..2], may_go_on[2..], "as if nobody had said it");
}
