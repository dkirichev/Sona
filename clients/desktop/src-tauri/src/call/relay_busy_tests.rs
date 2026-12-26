//! What a call says while the relay answers "later" (`relay_busy`, `outbox`): an answer, the word
//! that it won, a decline and a hang-up all get there once the relay takes them, and an answer that
//! cannot in time is given up aloud. And nothing goes out that the disk refused to keep.
//!
//! Real handlers and real sealing on both ends (`group_test_mesh::real_pair`): the pair's owner
//! calls the peer, whose stand-in relays refuse as many posts as they are told.

use std::collections::HashSet;
use std::sync::atomic::Ordering::SeqCst;
use std::time::Duration;

use client_core::callstate::{CallTerminalReason, CALL_RING_TIMEOUT_SECS};

use super::group_test_mesh::{real_pair, Device, Pair};
use super::ring_out_tests::{chips, place_call};
use crate::engine::observed;
use crate::outbox::{drain_call_outbox, put_off, queued_controls, ControlKey};
use crate::*;

/// The pair's owner calls, and the peer rings for `ring_left` seconds more.
async fn ringing(ring_left: u64) -> Pair {
    let pair = real_pair();
    let (offer, _, _) = place_call(&pair, ring_left).await;
    let event = pair.peer.open(&offer).await.expect("the offer opens");
    handle_call_signal(&pair.peer.inner, &pair.peer.client, event).await;
    assert!(pair.peer.inner.lock().await.incoming.is_some(), "rung");
    pair
}

/// What `at` posted from here on that `to` can open, once there is something: its relay takes it
/// after refusing `refusals` posts.
async fn gets_through(at: &Device, to: &Device, refusals: usize) -> Vec<InboundEvent> {
    at.asked.refuse_posts(refusals);
    drain_call_outbox(&at.inner, &at.client).await;
    let give_up = tokio::time::Instant::now() + Duration::from_secs(50);
    loop {
        let mut events = Vec::new();
        for envelope in at.take_posted() {
            let envelope = serde_json::from_value(envelope).unwrap();
            events.extend(to.open(&envelope).await);
        }
        if !events.is_empty() {
            assert_eq!(at.asked.refused.load(SeqCst), refusals);
            return events;
        }
        assert!(
            tokio::time::Instant::now() < give_up,
            "nothing got through after {} refusals",
            at.asked.refused.load(SeqCst)
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// More often than a control is tried that the relay simply refuses.
const OFTEN: usize = 7;

/// The callee answers, the relay is busy: the answer gets through as soon as it is not, the caller
/// takes it, and its word, put off as well, gets back.
#[tokio::test]
async fn an_answer_the_relay_puts_off_connects_when_it_may() {
    let _device = crate::test_device::share().await;
    let pair = ringing(CALL_RING_TIMEOUT_SECS).await;
    let (caller, callee) = (&pair.owner, &pair.peer);
    call_accept_inner(&callee.inner).await.unwrap();
    let answer = gets_through(callee, caller, OFTEN).await;
    assert!(matches!(
        &answer[..],
        [InboundEvent::CallAnswerClaimedV2 { .. }]
    ));
    for event in answer {
        handle_call_signal(&caller.inner, &caller.client, event).await;
    }
    let word = gets_through(caller, callee, OFTEN).await;
    assert!(matches!(&word[..], [InboundEvent::CallWinnerV2 { .. }]));
    assert!(callee.inner.lock().await.claiming.is_some(), "still waits");
    let _ = call_hangup_inner(&callee.inner).await;
}

/// Turned down, or hung up by the caller, while the relay is busy: the other end hears of it.
#[tokio::test]
async fn the_end_of_a_ring_gets_through_too() {
    let _device = crate::test_device::share().await;
    for by_caller in [false, true] {
        let pair = ringing(CALL_RING_TIMEOUT_SECS).await;
        let (from, to, reason) = if by_caller {
            call_hangup_inner(&pair.owner.inner).await.unwrap();
            let reason = CallTerminalReason::CallerCancelled;
            (&pair.owner, &pair.peer, reason)
        } else {
            call_decline_inner(&pair.peer.inner).await.unwrap();
            (&pair.peer, &pair.owner, CallTerminalReason::DeclinedHere)
        };
        let heard = gets_through(from, to, OFTEN).await;
        let [InboundEvent::CallTerminalV2 { reason: said, .. }] = &heard[..] else {
            panic!("{heard:?}");
        };
        assert_eq!(*said, reason);
        let _ = call_decline_inner(&pair.peer.inner).await;
    }
}

/// While the answer waits the page is told so, a line a second, and when it is through.
#[tokio::test]
async fn the_page_is_told_that_the_answer_waits() {
    let _device = crate::test_device::share().await;
    let pair = ringing(CALL_RING_TIMEOUT_SECS).await;
    let callee = &pair.peer;
    call_accept_inner(&callee.inner).await.unwrap();
    let (call, claim) = {
        let s = callee.inner.lock().await;
        let call = s.claiming.as_ref().unwrap().offer.call_instance_id.clone();
        (call, queued_controls(&s))
    };
    observed::take();
    let until = now_secs() + CALL_RING_TIMEOUT_SECS;
    let waits = super::relay_busy::answer_waits(&callee.inner, &call, &claim, until);
    let through = async {
        gets_through(callee, &pair.owner, 2).await;
    };
    tokio::join!(waits, through);
    let said = observed::take();
    let told = |secs: &str| {
        let what = [r#""kind":"waiting""#, r#""what":"connect""#, secs];
        said.iter().any(|e| what.iter().all(|w| e.contains(w)))
    };
    assert!(told(r#""secs":1"#) || told(r#""secs":2"#), "{said:?}");
    assert!(
        told(r#""secs":0"#),
        "and that it does not any more: {said:?}"
    );
    assert!(callee.inner.lock().await.claiming.is_some());
    let _ = call_hangup_inner(&callee.inner).await;
}

/// The relay takes nothing before the caller's ring has run out: the answer is given up then and
/// not a minute later, for the system and in the thread too, and it does not go out after all.
#[tokio::test]
async fn an_answer_that_cannot_get_there_in_time_is_given_up() {
    let _device = crate::test_device::share().await;
    let pair = ringing(2).await;
    let callee = &pair.peer;
    let ring = {
        let s = callee.inner.lock().await;
        s.incoming.as_ref().unwrap().ring_handle.clone()
    };
    call_accept_inner(&callee.inner).await.unwrap();
    assert!(eng().system_calls().contains(&ring));
    callee.asked.refuse_posts(usize::MAX);
    drain_call_outbox(&callee.inner, &callee.client).await;
    let give_up = tokio::time::Instant::now() + Duration::from_secs(30);
    while callee.inner.lock().await.claiming.is_some() {
        assert!(tokio::time::Instant::now() < give_up, "still waits");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        !eng().system_calls().contains(&ring),
        "the system's goes on"
    );
    assert_eq!(chips(callee, &pair.owner).await, ["📞 Call ended"]);
    assert!(callee.controls().await.is_empty());
    callee.asked.refuse_posts(0);
    tokio::time::sleep(Duration::from_millis(1600)).await;
    assert!(callee.take_posted().is_empty(), "answered a call given up");
    assert!(call_slot_free(&*callee.inner.lock().await));
}

/// Wait until the relay has put `word` off.
async fn refused(word: &HashSet<ControlKey>) {
    let give_up = tokio::time::Instant::now() + Duration::from_secs(20);
    while put_off(word).is_none() {
        assert!(tokio::time::Instant::now() < give_up, "never put off");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// The device that won cannot come into the room before it was told so: its time to does not run
/// while the relay puts that off.
#[tokio::test]
async fn the_winner_is_not_given_up_while_its_word_waits() {
    let _device = crate::test_device::share().await;
    let pair = ringing(CALL_RING_TIMEOUT_SECS).await;
    let caller = &pair.owner;
    let (room, word): (String, HashSet<ControlKey>) = {
        let mut s = caller.inner.lock().await;
        let call = s.call.as_ref().unwrap();
        let ended = EndedCall::of_call(call);
        let room = call.call_id.clone();
        // (Any control will do for the word.)
        let sent = tell_peer(&caller.client, &mut s, &ended, CallTerminalReason::Busy);
        (room, sent)
    };
    assert_eq!(word.len(), 1);
    caller.asked.refuse_posts(2);
    drain_call_outbox(&caller.inner, &caller.client).await;
    refused(&word).await;
    // (It runs while the word is on its way again; on a full machine that takes some of it.)
    let time = Duration::from_secs(1);
    assert!(super::relay_busy::winner_waits(&caller.inner, &room, &word, time).await);
    assert!(put_off(&word).is_none());
    assert_eq!(caller.asked.refused.load(SeqCst), 2, "given up before");
    // A call that is over is waited for no longer.
    let word = {
        let mut s = caller.inner.lock().await;
        let ended = EndedCall::of_call(&s.call.take().unwrap());
        tell_peer(&caller.client, &mut s, &ended, CallTerminalReason::Expired)
    };
    caller.asked.refuse_posts(usize::MAX);
    drain_call_outbox(&caller.inner, &caller.client).await;
    refused(&word).await;
    assert!(!super::relay_busy::winner_waits(&caller.inner, &room, &word, time).await);
    let _ = call_decline_inner(&pair.peer.inner).await;
}

/// The vault cannot be written: what was sealed is not posted, neither an offer nor an answer nor
/// the end of a call, and the user is told in words. The end goes out once the disk takes it.
#[tokio::test]
async fn nothing_of_a_call_is_posted_that_is_not_on_the_disk() {
    let _device = crate::test_device::share().await;
    // Calling.
    let pair = real_pair();
    let us = &pair.owner;
    us.asked.admit_joins();
    let full = disk_full(us).await;
    let slot = CallSlot::reserve_for(&us.inner, pair.peer_name)
        .await
        .unwrap();
    let started = super::start::start(&us.inner, pair.peer_name, &slot).await;
    let why = super::relay_busy::in_words(started.unwrap_err());
    assert_eq!(why, crate::outbox::NOT_SAVED);
    assert!(slot.release().await);
    // An offer whose write was not looked at (a resume's, a group's) is not posted either.
    let (offer, _, _) = place_call(&pair, CALL_RING_TIMEOUT_SECS).await;
    let _ = us.inner.lock().await.persist();
    let posted = crate::outbox::post_offers(&us.inner, &us.client, &[offer]).await;
    let error = posted[0].as_ref().unwrap_err().to_string();
    assert_eq!(super::relay_busy::in_words(error), crate::outbox::NOT_SAVED);
    // Hanging up: the terminal waits for the disk.
    let _ = call_hangup_inner(&us.inner).await;
    drain_call_outbox(&us.inner, &us.client).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(us.take_posted().is_empty(), "posted, and not on the disk");
    std::fs::remove_dir(&full).unwrap();
    let give_up = tokio::time::Instant::now() + Duration::from_secs(20);
    while us.take_posted().is_empty() {
        assert!(tokio::time::Instant::now() < give_up, "never went out");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Answering.
    let pair = ringing(CALL_RING_TIMEOUT_SECS).await;
    let callee = &pair.peer;
    let ring = {
        let s = callee.inner.lock().await;
        s.incoming.as_ref().unwrap().ring_handle.clone()
    };
    let full = disk_full(callee).await;
    observed::take();
    let _ = call_accept_inner(&callee.inner).await;
    let said = observed::take();
    assert!(
        said.iter().any(|e| e.contains(crate::outbox::NOT_SAVED)),
        "{said:?}"
    );
    assert!(!eng().system_calls().contains(&ring));
    assert!(call_slot_free(&*callee.inner.lock().await));
    std::fs::remove_dir(&full).unwrap();
    drain_call_outbox(&callee.inner, &callee.client).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(callee.take_posted().is_empty(), "answered after all");
}

/// Nor by a lock, which has no later moment to wait for.
#[tokio::test]
async fn a_lock_posts_nothing_that_is_not_on_the_disk() {
    let _device = crate::test_device::share().await;
    let pair = ringing(CALL_RING_TIMEOUT_SECS).await;
    let us = &pair.owner;
    let full = disk_full(us).await;
    let _ = call_hangup_inner(&us.inner).await;
    assert_eq!(us.controls().await.len(), 1);
    crate::outbox::hand_over_at_lock(&us.inner, &mut *us.inner.lock().await);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(us.take_posted().is_empty());
    std::fs::remove_dir(&full).unwrap();
    let _ = call_decline_inner(&pair.peer.inner).await;
}

/// From here on nothing can be written for `at`, until the directory is removed.
pub(super) async fn disk_full(at: &Device) -> std::path::PathBuf {
    let beside = crate::privfile::beside(&at.inner.lock().await.history_path());
    std::fs::create_dir(&beside).unwrap();
    beside
}
