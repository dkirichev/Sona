//! An offer sent before its sender left the call, delivered after the leave (`group_left`): at a
//! device outside the call, in it, ringing for it, told busy, and one locked in between. In the
//! call of three of `group_recover_mesh`: real accounts, real sealing, the real handlers.

use std::time::Duration;

use client_core::callstate::{CallTerminalReason, CALL_RING_TIMEOUT_SECS};

use super::group_recover::CADENCE;
use super::group_recover_mesh::*;
use super::group_test_mesh::*;
use crate::*;

/// All but `k`, the starter first: the last one out, she would call the ring off for good.
fn others(mesh: &Mesh, k: usize) -> Vec<usize> {
    let mut others: Vec<usize> = (0..mesh.nodes.len()).filter(|&j| j != k).collect();
    others.sort_by_key(|&j| j != mesh.alice());
    others
}

/// `from`'s offer for the mesh's call, stamped `created_at` — the ring's own (`resume` false: it
/// carries the ring's stamp whatever `created_at` says) or one of a way back — reaches `to`.
async fn offered(mesh: &Mesh, to: usize, from: usize, created_at: u64, resume: bool) {
    let sender = &mesh.nodes[from];
    let (group_id, ring) = (&mesh.g.group_id, &mesh.g.ring);
    let (name, key) = (&sender.name, &sender.dev.key);
    let event = if resume {
        offer_at(group_id, ring, name, key, &ticket(), created_at, true)
    } else {
        offer(group_id, ring, name, key, &ticket())
    };
    mesh.nodes[to].dev.deliver(event).await;
}

/// Everybody left; an offer each of them had sent before arrives last. Nobody is in the call.
#[tokio::test]
async fn an_offer_sent_before_the_leave_does_not_offer_the_call_again() {
    let mesh = mesh_of(3, CADENCE, false, CALL_RING_TIMEOUT_SECS).await;
    let sent = now_secs();
    let (k, rest) = (0, others(&mesh, 0));
    mesh.leave(k, false).await;
    assert!(mesh.seen(k).await.is_some(), "the others are in it");
    for &j in &rest {
        mesh.leave(j, false).await;
    }
    assert!(mesh.seen(k).await.is_none(), "everybody left");
    for &j in &rest {
        offered(&mesh, k, j, sent, true).await;
        offered(&mesh, k, j, sent, false).await;
        assert!(mesh.seen(k).await.is_none(), "offered with nobody in it");
    }
    // A later one is a member come back.
    offered(&mesh, k, rest[0], now_secs() + 2, true).await;
    let seen = mesh.seen(k).await.expect("somebody came back");
    assert_eq!(seen.present.len(), 1);
}

/// The same, with this device locked and unlocked between the leaves and the offers.
#[tokio::test]
async fn nor_after_a_lock() {
    let _device = crate::test_device::take().await;
    let mesh = mesh_of(3, CADENCE, false, CALL_RING_TIMEOUT_SECS).await;
    let sent = now_secs();
    let (k, rest) = (0, others(&mesh, 0));
    mesh.leave(k, false).await;
    for &j in &rest {
        mesh.leave(j, false).await;
    }
    do_lock(&mesh.nodes[k].dev.inner).await;
    super::group_lock_tests::unlock(&mesh, k).await;
    for &j in &rest {
        offered(&mesh, k, j, sent, true).await;
        offered(&mesh, k, j, sent, false).await;
    }
    assert!(mesh.seen(k).await.is_none(), "offered with nobody in it");
}

/// In the call: whoever left stays gone — not "connecting…" again, not pursued.
#[tokio::test]
async fn in_the_call_whoever_left_stays_gone() {
    let mesh = mesh_of(3, CADENCE, false, CALL_RING_TIMEOUT_SECS).await;
    let sent = now_secs();
    let (gone, rest) = (1, others(&mesh, 1));
    mesh.leave(gone, true).await;
    let name = &mesh.nodes[gone].name;
    for &j in &rest {
        offered(&mesh, j, gone, sent, true).await;
        offered(&mesh, j, gone, sent, false).await;
        let s = mesh.nodes[j].dev.inner.lock().await;
        let call = s.group_call.as_ref().expect("in the call");
        assert!(call.departed.contains(name), "taken for a return");
        assert!(!call.returning.contains(name) && call.recovering.is_empty());
    }
    // And one who comes back is taken in.
    offered(&mesh, rest[0], gone, now_secs() + 2, true).await;
    let s = mesh.nodes[rest[0]].dev.inner.lock().await;
    assert!(!s.group_call.as_ref().unwrap().departed.contains(name));
}

/// Rung: the last member's leave overtook the offer they made as they joined. The ring has
/// nobody to join.
#[tokio::test]
async fn a_ring_does_not_hold_who_left() {
    let _device = crate::test_device::share().await;
    let mesh = mesh_of(3, CADENCE, false, CALL_RING_TIMEOUT_SECS).await;
    let k = (0..3).find(|&k| k != mesh.alice()).unwrap();
    let rest = others(&mesh, k);
    let mut offers = mesh.unrung(k).await;
    let late = rest[1];
    offers.remove(&late);
    mesh.ring(k, &offers).await;
    for &j in &rest {
        mesh.leave(j, false).await;
    }
    offered(&mesh, k, late, 0, false).await;
    let ring = {
        let mut s = mesh.nodes[k].dev.inner.lock().await;
        s.group_incoming.take().expect("still within the grace")
    };
    eng().cancel_ring(&ring.ring_handle, "");
    assert!(ring.offers.is_empty(), "somebody who left is held");
}

/// One device declines the ring as another of the same account answers: the decline does not
/// hide that the member is in the call.
#[tokio::test]
async fn a_decline_does_not_hide_the_device_that_answered() {
    let mesh = mesh_of_with(3, CADENCE, false, CALL_RING_TIMEOUT_SECS, Some("bob")).await;
    let bob = mesh.nodes.iter().position(|n| n.name == "bob").unwrap();
    let second = mesh.nodes.len() - 1;
    let out = (0..3).find(|&k| k != bob).unwrap();
    mesh.leave(out, false).await;
    let device = &mesh.nodes[out].dev;
    {
        let mut s = device.inner.lock().await;
        // It knew nobody but the third member in it.
        super::group_seen::terminal_seen(
            &mut s,
            &mesh.g.group_id,
            &mesh.g.ring.call_instance,
            &mesh.nodes[bob].dev.key,
            "bob",
            false,
        );
        let key = &mesh.nodes[second].dev.key;
        super::group_left::note(&mut s, &mesh.g.ring.call_instance, key, true, now_secs());
    }
    offered(&mesh, out, bob, 0, false).await;
    let seen = mesh.seen(out).await.expect("the call is forgotten");
    assert!(seen.present.contains_key(&mesh.nodes[bob].dev.key));
}

/// Leaving and pressing "Join call" within the same second: everybody takes the return for one.
#[tokio::test]
async fn a_return_within_the_second_of_the_leave_is_a_return() {
    let mesh = mesh_of(3, CADENCE, false, CALL_RING_TIMEOUT_SECS).await;
    let (outside, k) = (0, 1);
    mesh.leave(outside, false).await;
    let key = mesh.nodes[k].dev.key.clone();
    let call = &mesh.g.ring.call_instance;
    for _ in 0..5 {
        while into_the_second() > 100 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let second = now_secs();
        mesh.leave(k, true).await;
        let seen = mesh.seen(outside).await.expect("one is in it");
        assert!(!seen.present.contains_key(&key), "the leave is not known");
        let watch = mesh.rejoin(k, CADENCE, |_, _| {}).await;
        let same_second = now_secs() == second;
        let stamped = {
            let s = mesh.nodes[k].dev.inner.lock().await;
            super::group_left::stamp(&s, call)
        };
        assert!(stamped > second, "a return stamped as old as the leave");
        // Before its second word.
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let seen = mesh.seen(outside).await.expect("two are in it");
        assert!(seen.present.contains_key(&key), "its return is not known");
        watch.abort();
        if same_second {
            return;
        }
    }
    panic!("never within one second: the machine is too slow for this test");
}

/// Milliseconds since the last full second.
fn into_the_second() -> u32 {
    let now = std::time::SystemTime::now();
    let now = now.duration_since(std::time::UNIX_EPOCH).unwrap();
    now.subsec_millis()
}

/// Back into a call whose last members' leaves were still on their way: it does not stay on
/// offer once they are in — hung up before anybody was heard, or given up on.
#[tokio::test]
async fn a_return_after_which_everybody_turned_out_to_have_left() {
    for hang_up in [true, false] {
        let mesh = mesh_of(3, CADENCE, false, CALL_RING_TIMEOUT_SECS).await;
        let (k, rest) = (0, others(&mesh, 0));
        mesh.leave(k, false).await;
        // They hang up, and their leaves are not here yet.
        for &j in &rest {
            super::group_end::group_call_hangup_inner(&mesh.nodes[j].dev.inner)
                .await
                .unwrap();
        }
        let watch = mesh
            .rejoin(k, CADENCE, |_, r| {
                r.probe = Duration::from_secs(2);
                r.give_up = Duration::from_secs(6);
            })
            .await;
        for &j in &rest {
            mesh.flush_controls(j).await;
        }
        if hang_up {
            super::group_end::group_call_hangup_inner(&mesh.nodes[k].dev.inner)
                .await
                .unwrap();
        } else {
            let began = tokio::time::Instant::now();
            assert!(watch.await.unwrap(), "not known to be over");
            assert!(began.elapsed() < Duration::from_secs(5), "tried to the end");
        }
        assert!(mesh.seen(k).await.is_none(), "offered with nobody in it");
    }
}

/// Told busy, this device waits for the ring's outcome on its other device; meanwhile everybody
/// in the call leaves.
#[tokio::test]
async fn a_ring_told_busy_does_not_leave_a_call_nobody_is_in() {
    let mesh = mesh_of_with(3, CADENCE, false, CALL_RING_TIMEOUT_SECS, Some("bob")).await;
    let k = mesh.nodes.iter().position(|n| n.name == "bob").unwrap();
    // (The starter first: the last one out, she would call the ring off.)
    let mut rest: Vec<usize> = (0..3).filter(|&j| j != k).collect();
    rest.sort_by_key(|&j| j != mesh.alice());
    mesh.unrung(k).await;
    mesh.nodes[k].dev.inner.lock().await.call_setup = true; // in another call
    for &j in &rest {
        offered(&mesh, k, j, 0, false).await;
    }
    for &j in &rest {
        mesh.leave(j, false).await;
    }
    let mut s = mesh.nodes[k].dev.inner.lock().await;
    s.call_setup = false;
    assert_eq!(s.busy_group_rings.len(), 1);
    super::busy_ring::over(
        &mut s,
        &mesh.g.ring.call_instance,
        CallTerminalReason::DeclinedElsewhere,
    );
    let seen = super::group_seen::running(&s, &mesh.g.group_id);
    assert!(seen.is_none(), "offered with nobody in it");
}

/// Hung up on one device and back on the other at once, whose clock is a little behind: a return.
#[tokio::test]
async fn a_return_on_another_device_is_not_held_against_its_clock() {
    let mesh = mesh_of_with(3, CADENCE, false, CALL_RING_TIMEOUT_SECS, Some("bob")).await;
    let bob = mesh.nodes.iter().position(|n| n.name == "bob").unwrap();
    let second = mesh.nodes.len() - 1;
    let stays = (0..3).find(|&k| k != bob).unwrap();
    mesh.leave(bob, true).await;
    let node = &mesh.nodes[second];
    let sent = |at: u64| {
        let (group_id, ring, key) = (&mesh.g.group_id, &mesh.g.ring, &node.dev.key);
        let mut event = offer_at(group_id, ring, "bob", key, &ticket(), at, true);
        if let InboundEvent::GroupCallOfferedV2 {
            caller_device_id, ..
        } = &mut event
        {
            caller_device_id.clone_from(&node.device_id);
        }
        mesh.nodes[stays].dev.deliver(event)
    };
    let gone = || async {
        let s = mesh.nodes[stays].dev.inner.lock().await;
        s.group_call.as_ref().unwrap().departed.contains("bob")
    };
    // One it sent long before the hang-up is old all the same.
    sent(now_secs() - 20).await;
    assert!(gone().await, "taken for a return");
    sent(now_secs() - 2).await;
    assert!(!gone().await, "the return is passed over");
}

/// `from`'s leave of the mesh's call, said at `at`, reaches `to`.
async fn left(mesh: &Mesh, to: usize, from: usize, at: u64) {
    let sender = &mesh.nodes[from].dev.key;
    let mut event = terminal(&mesh.g, sender, CallTerminalReason::DeclinedHere);
    if let InboundEvent::GroupCallTerminalV2 { expires_at, .. } = &mut event {
        *expires_at = at + client_core::callstate::CALL_SIGNAL_TTL_SECS;
    }
    let dev = &mesh.nodes[to].dev;
    handle_call_signal(&dev.inner, &dev.client, event).await;
}

/// The other way round: the leave arrives after the offer of the return that followed it. The
/// member is in the call, for who is in it and for who is not; the next leave counts.
#[tokio::test]
async fn a_leave_older_than_the_return_says_nothing() {
    let mesh = mesh_of(3, CADENCE, false, CALL_RING_TIMEOUT_SECS).await;
    let at = now_secs();
    let (returns, rest) = (1, others(&mesh, 1));
    let (inside, outside) = (rest[0], rest[1]);
    mesh.leave(outside, false).await;
    let name = &mesh.nodes[returns].name;
    for &j in &rest {
        offered(&mesh, j, returns, at + 1, true).await;
        left(&mesh, j, returns, at).await;
    }
    let gone = || async {
        let s = mesh.nodes[inside].dev.inner.lock().await;
        let call = s.group_call.as_ref().expect("in the call");
        call.departed.contains(name)
    };
    let known = || async {
        let seen = mesh.seen(outside).await;
        seen.is_some_and(|seen| seen.present.values().any(|there| there == name))
    };
    assert!(!gone().await, "marked as gone while they come in");
    assert!(known().await, "not known to be in it any more");
    for &j in &rest {
        left(&mesh, j, returns, at + 2).await;
    }
    assert!(gone().await, "a later leave counts for the call");
    assert!(!known().await, "a later leave counts outside it");
}
