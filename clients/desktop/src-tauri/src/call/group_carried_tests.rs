//! What a device takes along from one call of a group to the next — its user's mute, another
//! call's hold on the audio — and what it still owes somebody who was busy when it rang.

use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::time::Duration;

use super::group_world::*;
use super::switches::Mute;
use crate::*;

const SOON: Duration = Duration::from_secs(20);

/// The microphone of the call `k` is in is off.
async fn silent(world: &World, k: usize) -> bool {
    let s = world.inner(k).lock().await;
    let mute = &s.group_call.as_ref().expect("in a call").media.mute;
    mute.engine_flag().load(SeqCst)
}

/// `k` goes on from one call of the group to the next, as the ways do that are no press of the
/// button (`group_fallback`, `group_redirect`): the user muted the one they come from.
async fn goes_on_muted(world: &World, k: usize) -> tokio::task::JoinHandle<Result<(), String>> {
    let mute = Mute::new(Arc::new(AtomicBool::new(false)));
    mute.set_user(true);
    let (inner, group_id) = (world.inner(k).clone(), world.mesh.g.group_id.clone());
    let slot = {
        let mut s = inner.lock().await;
        super::group_glare::keep_mute(&mut s, &group_id, Some(mute));
        CallSlot::reserve_locked(&inner, &mut s).unwrap()
    };
    tokio::spawn(async move {
        let started = super::group::group_call_start_inner(&inner, &group_id).await;
        slot.release().await;
        started
    })
}

async fn rung(world: &World, k: usize) {
    world
        .until("it rings", SOON, || async {
            world.rings(k).await.is_some()
        })
        .await;
}

/// The group's call is being prepared, on the mute of the one before it, when somebody else's ring
/// comes first and is answered: on that mute.
#[tokio::test]
async fn a_ring_answered_instead_of_our_own_call_keeps_the_mute() {
    let world = world(3, None).await;
    let (first, second) = (0, 1);
    world.inner(second).lock().await.multi_device = true;
    let asked = &world.mesh.nodes[second].dev.asked;
    asked.hold_all_kt_reads();
    let press = goes_on_muted(&world, second).await;
    world
        .until("it asks", SOON, || async {
            asked.kt_holding.load(SeqCst) > 0
        })
        .await;
    world.call(first).await.unwrap().unwrap();
    world
        .until("the ring is answered", SOON, || async {
            world.inner(second).lock().await.group_claiming.is_some()
        })
        .await;
    asked.hold_kt_reads(None);
    press.await.unwrap().unwrap();
    world.together(&[first, second]).await;
    assert!(silent(&world, second).await, "heard");
}

/// Back into the call that runs, on that mute, and it is called off while the audio opens: the
/// group is rung instead, and on the mute.
#[tokio::test]
async fn a_return_overtaken_by_the_end_of_the_call_keeps_the_mute() {
    let world = world(3, None).await;
    let (starts, late) = (0, 1);
    world.call(starts).await.unwrap().unwrap();
    rung(&world, late).await;
    let over = world.rings(late).await.unwrap();
    super::group_end::group_call_decline_inner(world.inner(late))
        .await
        .unwrap();
    // (Long enough for the word to get there on a full machine.)
    world.seat(late).audio.store(4000, SeqCst);
    let press = goes_on_muted(&world, late).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    world.hang_up(starts).await;
    press.await.unwrap().unwrap();
    let rings = world.in_call(late).await.expect("the group is rung");
    assert_ne!(rings, over);
    assert!(silent(&world, late).await, "heard");
}

/// Another call takes the audio while a device waits for the group's other call, which it is on
/// its way into: held there from the first frame, and let go when that call ends.
#[tokio::test]
async fn a_hold_while_it_waits_for_the_other_call_goes_along() {
    let world = world(3, None).await;
    let (first, second, answers) = (0, 1, 2);
    world.takes(29, 5, 30);
    world.cut_off(first);
    world.call(second).await.unwrap().unwrap();
    rung(&world, answers).await;
    world.hold(Some(answers), Some(second));
    world.answer(answers).await;
    world.call(first).await.unwrap().unwrap();
    world.hold(Some(first), Some(answers));
    let handle = {
        let s = world.inner(answers).lock().await;
        s.group_claiming.as_ref().unwrap().offer.ring_handle.clone()
    };
    world.reconnect(first);
    world
        .until("it waits", SOON, || async {
            world.inner(answers).lock().await.crossing.waits()
        })
        .await;
    let system = |event: &str| format!(r#"{{"ring":"{handle}","event":"{event}"}}"#);
    handle_telecom_event(world.inner(answers), &system("inactive")).await;
    world.let_through();
    world.together(&[first, second, answers]).await;
    assert!(silent(&world, answers).await, "heard in two calls");
    handle_telecom_event(world.inner(answers), &system("active")).await;
    assert!(!silent(&world, answers).await, "still held");
}

/// Busy when the group was called, a member's device does not have the room the starter offered it
/// any more: its app was restarted since (one before 0.1.75 never kept it). They get into the call
/// after all, and are offered that room again, in which the starter waits for them — not one more,
/// which the starter would come to later.
#[tokio::test]
async fn whoever_was_busy_is_offered_the_starters_room_again() {
    let world = world(3, None).await;
    // (By key: this one owns the pair with each of the others.)
    let (starts, joins, busy) = (0, 1, 2);
    world.inner(busy).lock().await.call_setup = true;
    world.call(starts).await.unwrap().unwrap();
    let call = world.in_call(starts).await.unwrap();
    let rang_at = {
        let s = world.inner(starts).lock().await;
        s.group_call.as_ref().unwrap().deadline.created_at
    };
    world
        .until("told busy", SOON, || async {
            let s = world.inner(starts).lock().await;
            !s.group_call.as_ref().unwrap().refused.is_empty()
        })
        .await;
    {
        let mut s = world.inner(busy).lock().await;
        s.call_setup = false;
        s.busy_group_rings.clear();
        s.group_seen = Default::default();
    }
    rung(&world, joins).await;
    world.answer(joins).await;
    let group_id = &world.mesh.g.group_id;
    world
        .until("the call is there to be joined", SOON, || async {
            let s = world.inner(busy).lock().await;
            super::group_seen::running(&s, group_id).is_some()
        })
        .await;
    world.call(busy).await.unwrap().unwrap();
    assert_eq!(world.together(&[starts, joins, busy]).await, call);
    let s = world.inner(busy).lock().await;
    let rooms = &s.group_call.as_ref().unwrap().leg_rooms;
    let theirs = rooms[&world.mesh.nodes[starts].dev.key];
    assert_eq!(theirs, rang_at, "another room, later");
}

/// Two press call at once and one goes into the other's call, whose starter hangs up there and
/// then, with nobody heard in it yet: whoever pressed call still calls the group.
#[tokio::test]
async fn a_call_gone_into_and_called_off_unheard_leaves_the_press() {
    let world = world(3, None).await;
    let (first, second, third) = (0, 1, 2);
    world.cut_off(first);
    let presses = (world.call(first), world.call(second));
    presses.0.await.unwrap().unwrap();
    presses.1.await.unwrap().unwrap();
    let ours = world.in_call(first).await.unwrap();
    world.reconnect(first);
    world
        .until("the second goes into the first call", SOON, || async {
            let s = world.inner(second).lock().await;
            s.group_claiming.as_ref().is_some_and(|c| c.won.is_some())
        })
        .await;
    world.hold(Some(second), Some(first));
    world
        .until("it is in", SOON, || async {
            world.in_call(second).await.as_ref() == Some(&ours)
        })
        .await;
    assert!(world.hears(second).await.is_empty());
    world.hang_up(first).await;
    world
        .until("it calls the group", SOON, || async {
            let calls = world.in_call(second).await;
            calls.is_some() && calls.as_ref() != Some(&ours) && world.rings(third).await == calls
        })
        .await;
}
