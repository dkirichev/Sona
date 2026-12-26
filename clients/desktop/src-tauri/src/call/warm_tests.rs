//! What a call asks the relay before it rings or answers (`warm`), on a relay that answers late:
//! everything at once, a ring that comes meanwhile answered there and then, and an answer's
//! questions while its winner is being named.

use std::sync::atomic::Ordering::SeqCst;
use std::time::Duration;

use super::group_world::*;
use crate::privfile::counted::writes_in;

const SOON: Duration = Duration::from_secs(20);

/// The reads of the key log held at `k`'s relay.
fn held(world: &World, k: usize) -> usize {
    world.mesh.nodes[k].dev.asked.kt_holding.load(SeqCst)
}

/// `k`'s relay holds the key log's answers, and `k` asks for them: it is one that links devices.
async fn answers_late(world: &World, k: usize) {
    world.inner(k).lock().await.multi_device = true;
    world.mesh.nodes[k].dev.asked.hold_all_kt_reads();
}

#[tokio::test]
async fn a_call_asks_about_everybody_at_once() {
    let world = world(4, None).await;
    answers_late(&world, 0).await;
    let press = world.call(0);
    // The binding and the roster of three members, and our own. (And the log's head, for the clock.)
    world
        .until("everything asked", SOON, || async { held(&world, 0) >= 8 })
        .await;
    world.mesh.nodes[0].dev.asked.hold_kt_reads(None);
    press.await.unwrap().unwrap();
    let call = world.in_call(0).await.unwrap();
    world
        .until("the others ring", SOON, || async {
            let mut all = true;
            for k in 1..4 {
                all &= world.rings(k).await.as_ref() == Some(&call);
            }
            all
        })
        .await;
}

/// Somebody else's ring of the group gets here while the button's call is still asking: that ring
/// is answered, with no word from the relay yet.
#[tokio::test]
async fn a_ring_that_comes_meanwhile_is_answered_at_once() {
    let world = world(3, None).await;
    let (first, second) = (0, 1);
    answers_late(&world, second).await;
    let press = world.call(second);
    world
        .until("it asks", SOON, || async { held(&world, second) > 0 })
        .await;
    world.call(first).await.unwrap().unwrap();
    let call = world.in_call(first).await.unwrap();
    world
        .until("the ring is answered", SOON, || async {
            let s = world.inner(second).lock().await;
            let claim = s.group_claiming.as_ref();
            claim.is_some_and(|claim| claim.offer.call_instance == call)
        })
        .await;
    assert!(held(&world, second) > 0, "the relay had answered");
    world.mesh.nodes[second].dev.asked.hold_kt_reads(None);
    press.await.unwrap().unwrap();
    assert_eq!(world.together(&[first, second]).await, call);
}

/// The relay is asked when Answer is pressed, and by the time the winner's name is here there is
/// nothing left to ask.
#[tokio::test]
async fn an_answer_asks_while_it_waits_for_its_winner() {
    let world = world(3, None).await;
    let (starts, answers) = (0, 1);
    world.call(starts).await.unwrap().unwrap();
    let call = world.in_call(starts).await.unwrap();
    world
        .until("it rings", SOON, || async {
            world.rings(answers).await.as_ref() == Some(&call)
        })
        .await;
    answers_late(&world, answers).await;
    world.hold(Some(starts), Some(answers));
    world.answer(answers).await;
    world
        .until("everything asked", SOON, || async {
            held(&world, answers) == 6
        })
        .await;
    // (Not by the way in that is taken when no winner is named: `group_fallback`.)
    let waits = {
        let s = world.inner(answers).lock().await;
        s.group_claiming.as_ref().is_some_and(|c| c.won.is_none())
    };
    assert!(waits, "asked nothing until its answer was given up");
    let asked = &world.mesh.nodes[answers].dev.asked;
    asked.hold_kt_reads(None);
    world
        .until("answered", SOON, || async { held(&world, answers) == 0 })
        .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    asked.hold_all_kt_reads();
    world.let_through();
    assert_eq!(world.together(&[starts, answers]).await, call);
    assert_eq!(held(&world, answers), 0, "asked again");
}

/// Hung up while the members are being looked up: nobody rings, then or later, there is nothing
/// to say to anybody, and the line is free at once — for a press that is meant, too.
#[tokio::test]
async fn hanging_up_before_anybody_was_rung_rings_nobody() {
    let world = world(3, None).await;
    answers_late(&world, 0).await;
    let press = world.call(0);
    world
        .until("it asks", SOON, || async { held(&world, 0) > 0 })
        .await;
    world.hang_up(0).await;
    assert!(crate::call_slot_free(&*world.inner(0).lock().await));
    // Pressed again before the first one has noticed: that one rings, once.
    let again = world.call(0);
    tokio::time::sleep(Duration::from_millis(300)).await;
    world.hang_up(0).await;
    world.mesh.nodes[0].dev.asked.hold_kt_reads(None);
    press.await.unwrap().unwrap();
    again.await.unwrap().unwrap();
    tokio::time::sleep(Duration::from_millis(700)).await;
    for k in 1..3 {
        assert_eq!(world.rings(k).await, None, "{k} rings");
        assert!(world.lines(k).await.is_empty(), "{k} had a call");
    }
    assert_eq!(world.in_call(0).await, None);
    assert!(world.lines(0).await.is_empty(), "a call that never was");
    world.call(0).await.unwrap().unwrap();
    let call = world.in_call(0).await.unwrap();
    world
        .until("the others ring", SOON, || async {
            world.rings(1).await.as_ref() == Some(&call)
                && world.rings(2).await == Some(call.clone())
        })
        .await;
}

/// Hung up at a moment when the start is between two of its steps: the next one does not take the
/// line for its own again.
#[tokio::test]
async fn a_start_that_was_hung_up_does_not_go_on_with_its_next_step() {
    let world = world(3, None).await;
    let inner = world.inner(0).clone();
    let slot = crate::CallSlot::reserve(&inner).await.unwrap();
    world.hang_up(0).await;
    let group_id = world.mesh.g.group_id.clone();
    let next = super::group::start_fresh_group_call(&inner, &group_id).await;
    assert_eq!(next, Err(super::group_join::START_ENDED.into()));
    assert!(!slot.release().await);
    tokio::time::sleep(Duration::from_millis(300)).await;
    for k in 1..3 {
        assert_eq!(world.rings(k).await, None, "{k} rings");
    }
}

/// The same on the way back into a call that runs: hung up while the members are looked up, or
/// while the audio opens, this device is not in it after all, and nobody there hears of it.
#[tokio::test]
async fn hanging_up_on_the_way_back_into_a_call_stays_out_of_it() {
    let world = world(3, None).await;
    let (starts, stays, back) = (0, 1, 2);
    world.call(starts).await.unwrap().unwrap();
    for k in [stays, back] {
        world
            .until("it rings", SOON, || async {
                world.rings(k).await.is_some()
            })
            .await;
        world.answer(k).await;
    }
    world.together(&[starts, stays, back]).await;
    world.hang_up(back).await;
    world
        .until("they know", SOON, || async {
            world.hears(starts).await.len() == 1 && world.hears(stays).await.len() == 1
        })
        .await;
    for audio in [0, 1200] {
        if audio == 0 {
            answers_late(&world, back).await;
        }
        world.seat(back).audio.store(audio, SeqCst);
        let press = world.call(back);
        tokio::time::sleep(Duration::from_millis(400)).await;
        world.hang_up(back).await;
        world.mesh.nodes[back].dev.asked.hold_kt_reads(None);
        press.await.unwrap().unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(world.in_call(back).await, None, "in it, audio {audio}");
        assert!(crate::call_slot_free(&*world.inner(back).lock().await));
        assert_eq!(world.hears(starts).await.len(), 1);
    }
}

/// What is posted has to be on the disk, and a write can take seconds: the offers wait for that
/// one, and not for another to keep what was looked up before them, which nothing depends on.
#[tokio::test]
async fn the_offers_wait_for_one_write() {
    let world = world(3, None).await;
    let dir = {
        let mut s = world.inner(0).lock().await;
        s.multi_device = true;
        s.data_dir.clone()
    };
    let asked = &world.mesh.nodes[0].dev.asked;
    asked.hold_posts();
    let before = writes_in(&dir);
    let press = world.call(0);
    world
        .until("the offers are on their way", SOON, || async {
            asked.holding.load(SeqCst) > 0
        })
        .await;
    assert_eq!(writes_in(&dir) - before, 1);
    asked.let_posts_in();
    press.await.unwrap().unwrap();
}
