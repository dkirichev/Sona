//! The vault locking during a group call, in the call of three of `group_recover_mesh`:
//! real accounts, real sealing, the real lock and terminal handlers.
//!
//! A lock drops the keys, and a member's closed legs read at the others as a drop, not a
//! leave: they waited out the recovery for a member who was not coming back. The lock now
//! leaves the call as the hang-up does, before the keys go.

use std::time::Duration;

use client_core::callstate::CALL_RING_TIMEOUT_SECS;

use super::group_recover::CADENCE;
use super::group_recover_mesh::*;
use crate::engine::observed;
use crate::*;

/// Device `k` unlocks: its vault opened from disk and installed, as the unlock does.
pub(super) async fn unlock(mesh: &Mesh, k: usize) {
    let dev = &mesh.nodes[k].dev;
    let mut s = dev.inner.lock().await;
    assert!(s.account.is_none(), "locked");
    let blob = std::fs::read(s.vault_path()).expect("the vault");
    let account = crypto_core::unlock_bound("Test-Password-123!", None, &blob).unwrap();
    install_unlocked_account(&dev.inner, &mut s, account)
        .await
        .expect("unlocked");
}

/// Not the starter: a member of her call.
fn member(mesh: &Mesh) -> usize {
    (0..mesh.nodes.len()).find(|&k| k != mesh.alice()).unwrap()
}

/// A member locks in the middle of the call and unlocks: the call it left still runs, and its
/// button gets it back in — nobody rung, no member's other device either. It used to have
/// forgotten the call and to start a new one.
#[tokio::test]
async fn a_member_who_locked_and_unlocked_gets_back_into_the_call() {
    let mesh = mesh_of(3, CADENCE, false, CALL_RING_TIMEOUT_SECS).await;
    let k = member(&mesh);
    locked_and_back(&mesh, k).await;
}

/// So does the starter: others are in the call, so her lock leaves it like anyone's.
#[tokio::test]
async fn the_starter_who_locked_and_unlocked_gets_back_into_the_call() {
    let mesh = mesh_of(3, CADENCE, false, CALL_RING_TIMEOUT_SECS).await;
    let k = mesh.alice();
    locked_and_back(&mesh, k).await;
}

async fn locked_and_back(mesh: &Mesh, k: usize) {
    let _device = crate::test_device::take().await;
    do_lock(&mesh.nodes[k].dev.inner).await;
    mesh.legs_gone(k).await;
    assert!(mesh.seen(k).await.is_none(), "known while locked");
    unlock(mesh, k).await;
    let seen = mesh.seen(k).await.expect("the call it left is forgotten");
    assert_eq!(seen.present.len(), 2, "who was in it at the lock");
    assert!(seen.rooms.is_empty());
    observed::take();
    // Its leave settles before it comes back.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let watch = mesh
        .rejoin(k, CADENCE, |_, r| {
            r.probe = Duration::from_secs(6);
            r.give_up = Duration::from_secs(12);
        })
        .await;
    mesh.rejoined(k).await;
    assert!(!watch.await.unwrap(), "the return was given up on");
    let rang: Vec<String> = observed::take()
        .into_iter()
        .filter(|e| e.contains(r#""kind":"incoming""#))
        .collect();
    assert!(rang.is_empty(), "{rang:?}");
    // Taken back once: not offered again at the next unlock.
    let mut s = mesh.nodes[k].dev.inner.lock().await;
    assert!(s.history.take_running_calls(now_secs()).is_empty());
}

/// The others leave while it is locked: their words wait at the relay, and once they are
/// read after the unlock there is no call to join.
#[tokio::test]
async fn a_call_that_ended_during_the_lock_is_not_offered_once_its_leaves_are_read() {
    let _device = crate::test_device::take().await;
    let mesh = mesh_of(3, CADENCE, false, CALL_RING_TIMEOUT_SECS).await;
    let k = member(&mesh);
    do_lock(&mesh.nodes[k].dev.inner).await;
    mesh.legs_gone(k).await;
    unlock(&mesh, k).await;
    assert!(mesh.seen(k).await.is_some());
    for j in (0..3).filter(|&j| j != k) {
        mesh.leave(j, false).await;
    }
    assert!(mesh.seen(k).await.is_none(), "offered with nobody in it");
}

/// Locked while the group's call was still ringing here: it runs without us, joinable after
/// the unlock as after a missed ring.
#[tokio::test]
async fn a_ring_the_lock_ended_leaves_the_call_to_join() {
    let _device = crate::test_device::take().await;
    let mesh = mesh_of(3, CADENCE, false, CALL_RING_TIMEOUT_SECS).await;
    let k = member(&mesh);
    let offers = mesh.unrung(k).await;
    mesh.ring(k, &offers).await;
    do_lock(&mesh.nodes[k].dev.inner).await;
    assert!(mesh.nodes[k]
        .dev
        .inner
        .lock()
        .await
        .group_incoming
        .is_none());
    unlock(&mesh, k).await;
    let seen = mesh.seen(k).await.expect("the call that rang is forgotten");
    assert_eq!(seen.present.len(), 2);
    assert!(
        seen.rooms.is_empty(),
        "a room's ticket went through the vault"
    );
}

#[tokio::test]
async fn a_member_locking_is_heard_as_leaving() {
    let mesh = mesh_of(3, CADENCE, false, CALL_RING_TIMEOUT_SECS).await;
    let bob = mesh.nodes.iter().position(|n| n.name == "bob").unwrap();
    do_lock(&mesh.nodes[bob].dev.inner).await;
    mesh.legs_gone(bob).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    for j in (0..3).filter(|&j| j != bob) {
        loop {
            let left = {
                let s = mesh.nodes[j].dev.inner.lock().await;
                let call = s.group_call.as_ref().expect("the others stay in the call");
                call.departed.contains("bob")
            };
            if left {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "{}: bob's lock was never heard as his leaving",
                mesh.nodes[j].name
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    let s = mesh.nodes[bob].dev.inner.lock().await;
    assert!(s.account.is_none() && s.group_call.is_none());
}

/// With the network gone (a relay that accepts and never answers, as over a path that died),
/// the lock neither waits on it nor leaves anything holding the session; once the network is
/// back the others hear the leave.
#[tokio::test]
async fn a_lock_with_the_network_gone_waits_on_nothing() {
    let mesh = mesh_of(3, CADENCE, false, CALL_RING_TIMEOUT_SECS).await;
    let bob = mesh.nodes.iter().position(|n| n.name == "bob").unwrap();
    let dev = &mesh.nodes[bob].dev;
    dev.asked.set_net(super::test_relay::Net::BlackHole);
    tokio::time::timeout(Duration::from_secs(2), do_lock(&dev.inner))
        .await
        .expect("the lock waited on the network");
    mesh.legs_gone(bob).await;
    for _ in 0..20 {
        let free = tokio::time::timeout(Duration::from_millis(500), dev.inner.lock()).await;
        drop(free.expect("something holds the session after the lock"));
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    dev.asked.set_net(super::test_relay::Net::Up);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    for j in (0..3).filter(|&j| j != bob) {
        while !mesh.nodes[j]
            .dev
            .inner
            .lock()
            .await
            .group_call
            .as_ref()
            .is_some_and(|c| c.departed.contains("bob"))
        {
            assert!(
                tokio::time::Instant::now() < deadline,
                "{j} never heard bob leave"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

/// An unlock with the network gone finishes: its relay steps (capabilities, self-audit, key
/// top-up) run beside it, off the session lock (`cmd::unlock_steps`), so neither the unlock
/// nor any command after it waits on a request that is never answered.
#[tokio::test]
async fn an_unlock_with_the_network_gone_finishes() {
    // The unlock clears the device's locked-state generics: device state every test shares.
    let _device = crate::test_device::take().await;
    let mesh = mesh_of(3, CADENCE, false, CALL_RING_TIMEOUT_SECS).await;
    let bob = mesh.nodes.iter().position(|n| n.name == "bob").unwrap();
    let dev = &mesh.nodes[bob].dev;
    dev.asked.set_net(super::test_relay::Net::BlackHole);
    let mut s = dev.inner.lock().await;
    let account = s.account.take().unwrap();
    let bound = crate::cmd::setup::UNLOCK_STEP * 4 + Duration::from_secs(2);
    tokio::time::timeout(bound, install_unlocked_account(&dev.inner, &mut s, account))
        .await
        .expect("the unlock waited on the network")
        .expect("the unlock failed");
    assert!(s.account.is_some());
}
