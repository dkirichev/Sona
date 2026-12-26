//! A group's ring whose process ended while it rang (`ring_kept`), and its call that rings on: the
//! group's button gets into it, and only a call that is missed is said to be.

use std::time::Duration;

use client_core::callstate::{CallTerminalReason, CALL_RING_TIMEOUT_SECS};
use client_core::callstore::CallStore;

use super::group_test_mesh::{device, group, offer, ring_by, terminal, ticket, BOB};
use super::group_world::*;
use crate::*;

const SOON: Duration = Duration::from_secs(20);

/// The process ends, and the next one opens the vault: of calls it has what is on the disk.
async fn restart(inner: &Arc<Mutex<Session>>) {
    let mut s = inner.lock().await;
    if let Some(ring) = s.group_incoming.take() {
        eng().cancel_ring(&ring.ring_handle, "");
    }
    super::group_glare::clear(&mut s);
    super::group_seen::clear(&mut s);
    s.call_store = CallStore::default();
    load_call_store(&mut s);
    super::ring_kept::settle(inner, &s);
}

/// Rung, its app swiped away and opened again, and the group's button pressed while the call
/// still rings at its starter and the others: that is the call it gets into, whichever of the two
/// would have come first of two that cross.
#[tokio::test]
async fn the_button_gets_into_the_call_that_still_rings() {
    for (starts, returns) in [(0, 1), (1, 0)] {
        let world = world(3, None).await;
        load_call_store(&mut *world.inner(returns).lock().await);
        world.call(starts).await.unwrap().unwrap();
        let call = world.in_call(starts).await.unwrap();
        world
            .until("the others ring", SOON, || async {
                world.rings(returns).await.is_some() && world.rings(2).await.is_some()
            })
            .await;
        restart(world.inner(returns)).await;
        assert!(world.rings(returns).await.is_none());
        world.call(returns).await.unwrap().unwrap();
        assert_eq!(world.together(&[starts, returns]).await, call);
        assert_eq!(world.rings(2).await, Some(call), "rung by another");
        let s = world.inner(returns).lock().await;
        assert!(s.call_store.kept.is_empty(), "missed, though we are in it");
        drop(s);
        assert!(world.lines(returns).await.is_empty());
        world.afresh().await;
    }
}

/// Its starter gave the call up for another of the group. That one rings here, or has rung: there
/// is no missed call. One this device never hears of is another matter: somebody did call.
#[tokio::test]
async fn a_ring_given_up_for_another_call_is_not_missed() {
    let _device = crate::test_device::share().await;
    for follows in [true, false] {
        let g = group(CALL_RING_TIMEOUT_SECS);
        let bob = device(&g, "bob", BOB);
        load_call_store(&mut *bob.inner.lock().await);
        bob.rung(&g, &ticket()).await;
        restart(&bob.inner).await;
        let other = ring_by("alice", &g.alice_key, CALL_RING_TIMEOUT_SECS);
        let mut over = terminal(&g, &g.alice_key, CallTerminalReason::CallerCancelled);
        if let InboundEvent::GroupCallTerminalV2 { moved_to, .. } = &mut over {
            *moved_to = other.call_instance.clone();
        }
        handle_call_signal(&bob.inner, &bob.client, over).await;
        if follows {
            let rings = offer(&g.group_id, &other, "alice", &g.alice_key, &ticket());
            bob.deliver(rings).await;
        }
        tokio::time::sleep(Duration::from_millis(900)).await;
        let mut s = bob.inner.lock().await;
        let group = s.history.group(&g.group_id).expect("the group");
        let missed = group.messages.iter().filter(|m| m.body.contains("Missed"));
        assert_eq!(missed.count(), usize::from(!follows));
        assert_eq!(s.group_incoming.is_some(), follows);
        assert!(s.call_store.kept.is_empty());
        if let Some(ring) = s.group_incoming.take() {
            eng().cancel_ring(&ring.ring_handle, "");
        }
    }
}
