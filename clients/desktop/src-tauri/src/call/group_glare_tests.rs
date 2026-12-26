//! Several members start a call of the group at the same moment (`group_glare`), in the world of
//! `group_world`: the app's own button, Answer, Decline and hang-up, real sealing, every
//! envelope with a delay of its own.

use std::time::Duration;

use super::group_world::*;
use crate::*;

const SOON: Duration = Duration::from_secs(20);

/// The devices of `world` by the order of the rule: the call of the first goes on.
fn missed(lines: &[String]) -> bool {
    lines.iter().any(|line| line.contains("Missed"))
}

/// Every device of `all` is in a call with its microphone on.
async fn all_can_speak(world: &World, all: &[usize]) {
    for &k in all {
        let s = world.inner(k).lock().await;
        let mute = &s.group_call.as_ref().expect("in a call").media.mute;
        let silent = mute.engine_flag();
        assert!(!silent.load(std::sync::atomic::Ordering::SeqCst), "{k}");
    }
}

/// The user of `k`, on the way into a call of the group or in one, mutes the microphone.
async fn mute(world: &World, k: usize) {
    let s = world.inner(k).lock().await;
    let mute = super::group_end::mute_of(&s).expect("nothing to mute");
    mute.set_user(true);
}

/// The microphone of the call `k` is in is off.
async fn muted(world: &World, k: usize) -> bool {
    let s = world.inner(k).lock().await;
    let mute = &s.group_call.as_ref().expect("in a call").media.mute;
    mute.engine_flag().load(std::sync::atomic::Ordering::SeqCst)
}

/// Devices `all` ring, every one for `call`.
async fn all_ring(world: &World, all: &[usize], call: &str) {
    world
        .until("the others ring for it", SOON, || async {
            for &k in all {
                if world.rings(k).await.as_deref() != Some(call) {
                    return false;
                }
            }
            true
        })
        .await;
}

/// `starters` press the group's call button within the same moment, at most `apart` ms from one
/// another; envelopes take up to `most` ms. They end up in one call, the others ring for that
/// one, all of them answer, and nobody has a missed call.
async fn all_at_once(world: &World, starters: &[usize], seed: u64, apart: u64, most: u64) {
    world.takes(seed, 5, most);
    let n = world.mesh.nodes.len();
    let mut before = Vec::new();
    for k in 0..n {
        before.push(world.lines(k).await.len());
    }
    let mut presses = Vec::new();
    for (i, &k) in starters.iter().enumerate() {
        if i > 0 {
            tokio::time::sleep(Duration::from_millis(seed * 37 % (apart + 1))).await;
        }
        presses.push(world.call(k));
    }
    for press in presses {
        press.await.unwrap().expect("the start went well");
    }
    let call = world.together(starters).await;
    let rest: Vec<usize> = (0..n).filter(|k| !starters.contains(k)).collect();
    all_ring(world, &rest, &call).await;
    for &k in &rest {
        world.answer(k).await;
    }
    let everybody: Vec<usize> = (0..n).collect();
    assert_eq!(world.together(&everybody).await, call);
    all_can_speak(world, &everybody).await;
    // What was given up is forgotten everywhere, and left no trace.
    world
        .until("nothing is kept", SOON, || async {
            let mut kept = 0;
            for k in 0..n {
                kept += world.inner(k).lock().await.crossing.rivals().len();
            }
            kept == 0
        })
        .await;
    for (k, before) in before.iter().enumerate() {
        let lines = world.lines(k).await;
        assert!(!missed(&lines[*before..]), "{k}: {:?}", &lines[*before..]);
    }
}

#[tokio::test]
async fn two_who_call_at_once_end_up_in_one_call() {
    let world = world(4, None).await;
    for seed in 1..=8 {
        let starters = [[0, 1], [3, 1], [2, 3], [0, 3]][seed as usize % 4];
        let most = [20, 150, 600][seed as usize % 3];
        all_at_once(&world, &starters, seed, 60, most).await;
        world.afresh().await;
    }
}

#[tokio::test]
async fn three_who_call_at_once_end_up_in_one_call() {
    let world = world(4, None).await;
    for seed in 1..=5 {
        let starters = [[0, 1, 2], [3, 1, 0], [2, 3, 1]][seed as usize % 3];
        let most = [150, 400][seed as usize % 2];
        all_at_once(&world, &starters, seed, 60, most).await;
        world.afresh().await;
    }
}

/// One of the two is of the version before the rule and does not give way, whatever the order:
/// the other does.
#[tokio::test]
async fn towards_an_older_version_the_other_gives_way() {
    for old in [0, 3] {
        let world = world(4, None).await;
        world.is_old(old).await;
        for (seed, new) in [(1, 1), (2, 2)] {
            world.takes(seed, 5, 100);
            let theirs = world.call(old);
            let ours = world.call(new);
            theirs.await.unwrap().unwrap();
            ours.await.unwrap().unwrap();
            let call = world.together(&[old, new]).await;
            let rest: Vec<usize> = (0..4).filter(|k| ![old, new].contains(k)).collect();
            all_ring(&world, &rest, &call).await;
            for &k in &rest {
                assert!(!missed(&world.lines(k).await));
                world.answer(k).await;
            }
            assert_eq!(world.together(&[0, 1, 2, 3]).await, call);
            world.afresh().await;
        }
    }
}

/// A member of the version before the rule holds the ring it had first, and refuses the other.
/// The one it holds is given up: it is rung for the one that goes on, by whoever comes into it.
#[tokio::test]
async fn an_older_member_is_rung_for_the_call_that_goes_on() {
    let world = world(4, None).await;
    let (first, second, old, other) = (0, 1, 2, 3); // the first's call goes on
    world.is_old(old).await;
    world.takes(3, 5, 30);
    // The call that loses reaches it first, and its starter not yet.
    world.cut_off(first);
    let loses = world.call(second);
    all_ring_for_any(&world, &[old, other]).await;
    let wins = world.call(first);
    wins.await.unwrap().unwrap();
    world.let_through();
    loses.await.unwrap().unwrap();
    let call = world.together(&[first, second]).await;
    all_ring(&world, &[old, other], &call).await;
    for k in [old, other] {
        world.answer(k).await;
    }
    assert_eq!(world.together(&[0, 1, 2, 3]).await, call);
}

async fn all_ring_for_any(world: &World, all: &[usize]) {
    world
        .until("they ring", SOON, || async {
            for &k in all {
                if world.rings(k).await.is_none() {
                    return false;
                }
            }
            true
        })
        .await;
}

/// The call that would lose has somebody in it by the time the other's ring gets there: it goes
/// on, and the other's starter, alone, comes to it — whoever rang for hers with her.
#[tokio::test]
async fn a_call_people_talk_in_is_not_given_up() {
    let world = world(4, None).await;
    let (first, second, joins, rings) = (0, 1, 2, 3);
    world.takes(5, 5, 30);
    world.cut_off(first);
    let theirs = world.call(second);
    all_ring_for_any(&world, &[joins]).await;
    world.answer(joins).await;
    theirs.await.unwrap().unwrap();
    let call = world.together(&[second, joins]).await;
    world.call(first).await.unwrap().unwrap();
    // A cellular call has taken the audio meanwhile.
    let held = |s: &Session| {
        let mute = &s.group_call.as_ref().expect("in a call").media.mute;
        mute.engine_flag()
    };
    {
        let s = world.inner(first).lock().await;
        s.group_call.as_ref().unwrap().media.mute.set_held(true);
    }
    // (Its audio takes longer to open than what it keeps is looked at.)
    let audio = &world.seat(first).audio;
    audio.store(700, std::sync::atomic::Ordering::SeqCst);
    world.let_through();
    assert_eq!(world.together(&[first, second, joins]).await, call);
    let flag = held(&*world.inner(first).lock().await);
    assert!(flag.load(std::sync::atomic::Ordering::SeqCst), "heard");
    assert!(world.lines(first).await.is_empty(), "a line for its own");
    all_ring(&world, &[rings], &call).await;
    assert!(!missed(&world.lines(rings).await));
    world.answer(rings).await;
    assert_eq!(world.together(&[0, 1, 2, 3]).await, call);
}

/// How far somebody has got into the call that is given up.
#[derive(Clone, Copy, PartialEq)]
enum Got {
    /// Their answer has not reached the starter.
    Answered,
    /// Named winner, their audio opening.
    Joining,
    /// Up here, and nobody heard yet.
    In,
}

/// Somebody has answered the call that is given up, and its starter does not know of them: they
/// get into the one that goes on without another press.
#[tokio::test]
async fn whoever_answered_the_call_given_up_comes_along() {
    use std::sync::atomic::Ordering::SeqCst;
    for got in [Got::Answered, Got::Joining, Got::In] {
        let world = world(4, None).await;
        let (first, second, answers, rings) = (0, 1, 2, 3);
        world.takes(7, 5, 30);
        world.cut_off(first);
        world.call(second).await.unwrap().unwrap();
        all_ring_for_any(&world, &[answers, rings]).await;
        if got == Got::Joining {
            world.seat(answers).audio.store(1500, SeqCst);
        }
        if got == Got::Answered {
            world.hold(Some(answers), Some(second));
        }
        world.answer(answers).await;
        if got != Got::Answered {
            world
                .until("it has won", SOON, || async {
                    let s = world.inner(answers).lock().await;
                    let won = s.group_claiming.as_ref().map(|c| c.won.is_some());
                    won.unwrap_or(s.group_call.is_some())
                })
                .await;
            // The starter hears no more of it, and has forgotten whom it named.
            world.hold(Some(answers), Some(second));
            let mut s = world.inner(second).lock().await;
            let gc = s.group_call.as_mut().expect("it rings");
            gc.answer_arbiters.clear();
        }
        if got == Got::In {
            let up = || async { world.in_call(answers).await.is_some() };
            world.until("it is up", SOON, up).await;
        }
        // Of anybody in it the first is not told either.
        world.hold(Some(answers), Some(first));
        world.call(first).await.unwrap().unwrap();
        let goes_on = world.in_call(first).await.unwrap();
        world.reconnect(first);
        let call = world.together(&[first, second]).await;
        assert_eq!(call, goes_on);
        world.let_through();
        assert_eq!(world.together(&[first, second, answers]).await, call);
        all_can_speak(&world, &[first, second, answers]).await;
        all_ring(&world, &[rings], &call).await;
        for k in [answers, rings] {
            assert!(!missed(&world.lines(k).await), "{:?}", world.lines(k).await);
        }
    }
}

/// The one whose call goes on hangs up just as the other has given its own up for it: the
/// other's user still wants to call the group, and does.
#[tokio::test]
async fn a_call_given_up_for_one_that_is_hung_up_rings_after_all() {
    for silent in [false, true] {
        given_up_for_one_hung_up(silent).await;
    }
}

/// `silent`: the user mutes the microphone on the way, and it stays off in the call they ring.
async fn given_up_for_one_hung_up(silent: bool) {
    let world = world(3, None).await;
    let (first, second, rings) = (0, 1, 2);
    world.takes(9, 5, 30);
    let theirs = world.call(first);
    let ours = world.call(second);
    // The answer to the call that goes on does not get there.
    world.hold(Some(second), Some(first));
    theirs.await.unwrap().unwrap();
    ours.await.unwrap().unwrap();
    world
        .until("the other gave way", SOON, || async {
            world.inner(second).lock().await.group_claiming.is_some()
        })
        .await;
    if silent {
        mute(&world, second).await;
    }
    let hung_up = world.in_call(first).await.unwrap();
    world.hang_up(first).await;
    world.let_through();
    world
        .until("the group is rung", SOON, || async {
            let call = world.in_call(second).await;
            call.is_some_and(|call| call != hung_up)
        })
        .await;
    let call = world.in_call(second).await.unwrap();
    all_ring(&world, &[first, rings], &call).await;
    world.answer(first).await;
    world.answer(rings).await;
    assert_eq!(world.together(&[0, 1, 2]).await, call);
    all_can_speak(&world, &[first, rings]).await;
    assert_eq!(muted(&world, second).await, silent);
}

/// Rung by both, a member turns the group's call down: neither rings on, here or on their other
/// device, whichever of the two each was showing.
#[tokio::test]
async fn turning_the_ring_down_quiets_both_calls_on_every_device() {
    let world = world(4, Some("bob")).await;
    let names: Vec<&str> = world.mesh.nodes.iter().map(|n| n.name.as_str()).collect();
    let bob = names.iter().position(|n| *n == "bob").unwrap();
    let second = 4;
    let starters: Vec<usize> = (0..4).filter(|&k| k != bob).take(2).collect();
    world.takes(11, 5, 30);
    // Neither starter hears of the other: both calls ring on.
    world.hold(Some(starters[0]), Some(starters[1]));
    world.hold(Some(starters[1]), Some(starters[0]));
    for &k in &starters {
        world.call(k).await.unwrap().unwrap();
    }
    world
        .until("both devices know both", SOON, || async {
            let mut both = true;
            for k in [bob, second] {
                let s = world.inner(k).lock().await;
                both &= s.group_incoming.is_some() && s.crossing.rivals().len() == 1;
            }
            both
        })
        .await;
    super::group_end::group_call_decline_inner(world.inner(bob))
        .await
        .unwrap();
    world
        .until("the other device is quiet", SOON, || async {
            world.rings(second).await.is_none()
        })
        .await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    for k in [bob, second] {
        assert!(world.rings(k).await.is_none(), "{k} rings again");
        let lines = world.lines(k).await;
        assert!(!missed(&lines), "{lines:?}");
    }
    let declined = world.lines(bob).await;
    assert_eq!(declined, ["📞 Declined group call"]);
}

/// A member gets into a call that was started on one device of an account: the other device of
/// that account does not ring for it. Its button gets into the call.
#[tokio::test]
async fn the_starters_other_device_does_not_ring() {
    // Started on the linked device, and on the primary.
    for linked in [true, false] {
        let world = world(3, Some("alice")).await;
        let alice = world.mesh.alice();
        let (starts, other) = if linked { (3, alice) } else { (alice, 3) };
        let joins = (0..3).find(|&k| k != alice).unwrap();
        world.takes(13, 5, 30);
        world.call(starts).await.unwrap().unwrap();
        all_ring_for_any(&world, &[joins]).await;
        // Its own word to its other device comes late.
        world.hold(Some(starts), Some(other));
        world.answer(joins).await;
        world
            .until("the call is known there", SOON, || async {
                let s = world.inner(other).lock().await;
                assert!(s.group_incoming.is_none(), "it rings");
                super::group_seen::running(&s, &world.mesh.g.group_id).is_some()
            })
            .await;
        world.let_through();
        let call = world.in_call(starts).await.unwrap();
        // Pressed there, the call moves to it. (Not within the same two seconds: those are the
        // same moment, for which our devices have an order of their own.)
        tokio::time::sleep(Duration::from_secs(3)).await;
        world.call(other).await.unwrap().unwrap();
        assert_eq!(world.together(&[other, joins]).await, call);
        world
            .until("it moved", SOON, || async {
                world.in_call(starts).await.is_none()
            })
            .await;
        assert!(world.lines(other).await.is_empty());
        // And once the member it was with has left, nobody's button offers it.
        world.hang_up(joins).await;
        world.hang_up(other).await;
        world
            .until("nobody offers it", SOON, || async {
                for k in 0..4 {
                    let s = world.inner(k).lock().await;
                    if super::group_seen::running(&s, &world.mesh.g.group_id).is_some() {
                        return false;
                    }
                }
                true
            })
            .await;
    }
}

/// Turning down a ring for a call on one device does not end that call on the device of the same
/// account that is in it, or started it — by the encrypted word nor by the wake-up's.
#[tokio::test]
async fn a_decline_on_another_device_does_not_end_the_call_here() {
    use client_core::callstate::CallTerminalReason::DeclinedElsewhere;
    let world = world(3, Some("alice")).await;
    let alice = world.mesh.alice();
    let joins = (0..3).find(|&k| k != alice).unwrap();
    world.takes(17, 5, 30);
    world.call(alice).await.unwrap().unwrap();
    all_ring_for_any(&world, &[joins]).await;
    let (call, ring) = {
        let s = world.inner(alice).lock().await;
        let gc = s.group_call.as_ref().unwrap();
        (gc.call_instance.clone(), gc.ring_id.clone())
    };
    {
        let client = world.mesh.nodes[3].dev.client.clone();
        let mut s = world.inner(3).lock().await;
        assert!(ring_terminal_selfsync(&client, &mut s, &call, &ring, DeclinedElsewhere) != 0);
    }
    tokio::time::sleep(Duration::from_millis(400)).await;
    world.answer(joins).await;
    assert_eq!(world.together(&[alice, joins]).await, call);
}

/// Locked while the group is called; the starter leaves the call to the member who joined, and
/// that one leaves it too: unlocked then, the phone neither rings on for it nor offers it.
#[tokio::test]
async fn a_call_that_came_and_went_during_a_lock_leaves_nothing() {
    let device = crate::test_device::take().await;
    let world = world_on(device, 3, None).await;
    let (starts, joins, locked) = (0, 1, 2);
    world.takes(19, 5, 30);
    do_lock(world.inner(locked)).await;
    world.call(starts).await.unwrap().unwrap();
    all_ring_for_any(&world, &[joins]).await;
    world.answer(joins).await;
    world.together(&[starts, joins]).await;
    world.hang_up(starts).await;
    world.hang_up(joins).await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    super::group_lock_tests::unlock(&world.mesh, locked).await;
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let s = world.inner(locked).lock().await;
    assert!(
        s.group_incoming.is_none(),
        "it rings with nobody in the call"
    );
    let seen = super::group_seen::running(&s, &world.mesh.g.group_id);
    assert!(seen.is_none(), "offered with nobody in it");
}

/// Rung for the call that is given up and not reached yet by the ring of the other one: the ring
/// ends without a missed call, and comes back for the other when somebody gets into it.
#[tokio::test]
async fn a_ring_given_up_for_a_call_not_heard_of_yet_is_not_missed() {
    let world = world(3, None).await;
    let (first, second, rings) = (0, 1, 2);
    world.takes(23, 5, 30);
    world.cut_off(first);
    world.call(second).await.unwrap().unwrap();
    all_ring_for_any(&world, &[rings]).await;
    world.call(first).await.unwrap().unwrap();
    world.reconnect(first);
    // Of the first's call it hears by the second alone.
    world.hold(Some(first), Some(rings));
    let call = world.together(&[first, second]).await;
    all_ring(&world, &[rings], &call).await;
    assert!(!missed(&world.lines(rings).await));
    world.let_through();
    world.answer(rings).await;
    assert_eq!(world.together(&[0, 1, 2]).await, call);
}

/// A member who has answered the call given up waits for the offer of the other one, and ends it
/// from the system meanwhile (a headset, a watch, the notification shade): it is over.
#[tokio::test]
async fn ended_from_the_system_while_it_waits_for_the_other_call() {
    let world = world(3, None).await;
    let (first, second, answers) = (0, 1, 2);
    world.takes(29, 5, 30);
    world.cut_off(first);
    world.call(second).await.unwrap().unwrap();
    all_ring_for_any(&world, &[answers]).await;
    world.hold(Some(answers), Some(second));
    world.answer(answers).await;
    world.call(first).await.unwrap().unwrap();
    world.hold(Some(first), Some(answers));
    let handle = {
        let s = world.inner(answers).lock().await;
        s.group_claiming.as_ref().unwrap().offer.ring_handle.clone()
    };
    world.reconnect(first);
    // (All that the second sends from its answer on is held from this member too.)
    world
        .until("it waits", SOON, || async {
            world.inner(answers).lock().await.crossing.waits()
        })
        .await;
    super::system::disconnected(world.inner(answers), &handle).await;
    let s = world.inner(answers).lock().await;
    assert!(!s.crossing.waits() && s.group_claiming.is_none() && s.group_call.is_none());
    assert!(call_slot_free(&s) && !eng().system_calls().contains(&handle));
}

/// The one who starts a call and has named somebody's answer the winner is not alone, whatever
/// has been heard of them yet: that call goes on, and nobody who answered it is rung again.
#[tokio::test]
async fn a_call_somebody_has_been_let_into_is_not_given_up() {
    let world = world(3, None).await;
    let (first, second, answers) = (0, 1, 2);
    world.takes(31, 5, 30);
    world.cut_off(first);
    world.call(second).await.unwrap().unwrap();
    all_ring_for_any(&world, &[answers]).await;
    // Whom the second names does not hear of it yet, and is not on the way in.
    world.hold(Some(second), Some(answers));
    world.answer(answers).await;
    world
        .until("it is named", SOON, || async {
            let s = world.inner(second).lock().await;
            let arbiters = &s.group_call.as_ref().unwrap().answer_arbiters;
            arbiters.values().any(|a| a.winner().is_some())
        })
        .await;
    let goes_on = world.in_call(second).await.unwrap();
    world.call(first).await.unwrap().unwrap();
    world.reconnect(first);
    tokio::time::sleep(Duration::from_secs(1)).await;
    world.let_through();
    assert_eq!(world.together(&[first, second, answers]).await, goes_on);
}

/// The press comes just after the other's ring got here, before the page has shown it: it
/// answers that ring.
#[tokio::test]
async fn a_press_that_meets_the_ring_answers_it() {
    let world = world(3, None).await;
    let (first, second, rings) = (0, 1, 2);
    world.takes(37, 5, 30);
    world.call(first).await.unwrap().unwrap();
    let call = world.in_call(first).await.unwrap();
    all_ring(&world, &[second, rings], &call).await;
    world.call(second).await.unwrap().unwrap();
    assert_eq!(world.together(&[first, second]).await, call);
    assert_eq!(world.rings(rings).await, Some(call));
    assert!(world.lines(second).await.is_empty());
}

/// The answer to the call that goes on never gets a winner's name: this device gets in as one
/// coming back, and on the mute its user has set.
#[tokio::test]
async fn an_answer_nobody_decides_gets_in_on_its_mute() {
    let world = world(3, None).await;
    let (first, second) = (0, 1);
    world.takes(41, 5, 30);
    let theirs = world.call(first);
    let ours = world.call(second);
    world.hold(Some(second), Some(first));
    theirs.await.unwrap().unwrap();
    ours.await.unwrap().unwrap();
    world
        .until("the other gave way", SOON, || async {
            world.inner(second).lock().await.group_claiming.is_some()
        })
        .await;
    mute(&world, second).await;
    let call = world.in_call(first).await.unwrap();
    world
        .until("it goes in by itself", SOON, || async {
            world.in_call(second).await.as_ref() == Some(&call)
        })
        .await;
    world.let_through();
    assert_eq!(world.together(&[first, second]).await, call);
    assert!(muted(&world, second).await, "heard");
}

/// The answered call goes over into one this device has turned down a moment ago. That runs, and
/// its user wants to be in a call of the group: they get into it, on the mute they have set.
#[tokio::test]
async fn a_call_turned_down_before_is_one_to_go_on_into() {
    let world = world(3, None).await;
    let (first, second, answers) = (0, 1, 2);
    world.takes(43, 5, 30);
    world.hold(Some(first), Some(second));
    world.call(first).await.unwrap().unwrap();
    let call = world.in_call(first).await.unwrap();
    all_ring(&world, &[answers], &call).await;
    super::group_end::group_call_decline_inner(world.inner(answers))
        .await
        .unwrap();
    world.call(second).await.unwrap().unwrap();
    all_ring_for_any(&world, &[answers]).await;
    world.hold(Some(answers), Some(second));
    world.answer(answers).await;
    {
        let mut s = world.inner(answers).lock().await;
        let claim = s.group_claiming.as_mut().expect("answered");
        claim.carried.mute = Some(super::switches::Mute::new(Arc::default()));
    }
    mute(&world, answers).await;
    world.free(first, second);
    assert_eq!(world.together(&[first, second]).await, call);
    world.let_through();
    assert_eq!(world.together(&[first, second, answers]).await, call);
    assert!(muted(&world, answers).await, "heard");
}

/// A call its starter has talked in, alone in it again and gone over into the other one, is in
/// the chat as any call is.
#[tokio::test]
async fn a_call_that_was_talked_in_keeps_its_line() {
    let world = world(3, None).await;
    let (first, second, joins) = (0, 1, 2);
    world.takes(47, 5, 30);
    world.cut_off(first);
    world.hold(Some(joins), Some(first));
    world.call(second).await.unwrap().unwrap();
    all_ring_for_any(&world, &[joins]).await;
    world.answer(joins).await;
    world.together(&[second, joins]).await;
    world.hang_up(joins).await;
    world
        .until("alone again", SOON, || async {
            world.hears(second).await.is_empty()
        })
        .await;
    world.call(first).await.unwrap().unwrap();
    let call = world.in_call(first).await.unwrap();
    world.reconnect(first);
    assert_eq!(world.together(&[first, second]).await, call);
    let lines = world.lines(second).await;
    assert!(lines.len() == 1 && !missed(&lines), "{lines:?}");
}

/// Pressed "Join call" for one that nobody is in any more, and muted on the way: the call the
/// group is rung with instead is on that mute.
#[tokio::test]
async fn a_return_that_rings_the_group_keeps_its_mute() {
    let world = world(3, None).await;
    let (starts, joins, late) = (0, 1, 2);
    world.takes(53, 5, 30);
    world.call(starts).await.unwrap().unwrap();
    let over = world.in_call(starts).await.unwrap();
    all_ring(&world, &[joins, late], &over).await;
    world.answer(joins).await;
    world.together(&[starts, joins]).await;
    super::group_end::group_call_decline_inner(world.inner(late))
        .await
        .unwrap();
    world.cut_off(late);
    world.hang_up(joins).await;
    world.hang_up(starts).await;
    let press = world.call(late);
    world
        .until("on its way back", SOON, || async {
            world.in_call(late).await.as_ref() == Some(&over)
        })
        .await;
    mute(&world, late).await;
    press.await.unwrap().unwrap();
    world.reconnect(late); // the leaves get here
    world
        .until("the group is rung", SOON, || async {
            let call = world.in_call(late).await;
            call.is_some_and(|call| call != over)
        })
        .await;
    assert!(muted(&world, late).await, "heard");
    // The next one its user starts is not.
    world.hang_up(late).await;
    world.call(late).await.unwrap().unwrap();
    assert!(!muted(&world, late).await, "silent");
}

/// Muted while the call waits for a relay that takes no more just now: silent once it rings.
#[tokio::test]
async fn a_call_that_waits_for_the_relay_keeps_its_mute() {
    let world = world(3, None).await;
    let asked = &world.mesh.nodes[0].dev.asked;
    asked.refuse_posts(usize::MAX);
    let press = world.call(0);
    world
        .until("it starts", SOON, || async {
            world.inner(0).lock().await.group_starting.is_some()
        })
        .await;
    mute(&world, 0).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    asked.refuse_posts(0);
    press.await.unwrap().unwrap();
    assert!(muted(&world, 0).await, "heard");
}

/// Two calls ring, the one shown is answered over the lock screen and called off before the
/// unlock: the other rings in its place, as a ring of its own to the system.
#[tokio::test]
async fn the_ring_after_one_answered_over_the_lock_screen_is_a_new_one() {
    let world = world(3, None).await;
    let (first, second, rings) = (0, 1, 2);
    world.takes(59, 5, 30);
    world.hold(Some(first), Some(second));
    world.hold(Some(second), Some(first));
    world.call(second).await.unwrap().unwrap();
    all_ring_for_any(&world, &[rings]).await;
    world.call(first).await.unwrap().unwrap();
    let shown = world.in_call(first).await.unwrap();
    all_ring(&world, &[rings], &shown).await;
    let handle = {
        let mut s = world.inner(rings).lock().await;
        let handle = s.group_incoming.as_ref().unwrap().ring_handle.clone();
        s.pending_unlock = Some(PendingUnlock {
            call_instance_id: shown,
            ring_handle: handle.clone(),
            group: true,
            needs_presence: false,
            press: 0,
            vouched: false,
            wants_credential: false,
            expires_at: now_secs() + 30,
        });
        handle
    };
    world.hang_up(first).await;
    let next = world.in_call(second).await.unwrap();
    all_ring(&world, &[rings], &next).await;
    let s = world.inner(rings).lock().await;
    assert_ne!(s.group_incoming.as_ref().unwrap().ring_handle, handle);
}
