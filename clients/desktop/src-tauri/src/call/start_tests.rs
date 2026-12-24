//! Placing a call (`start`) while the relay answers "later" (`relay_busy`): the press stands, and
//! the call rings when the relay takes it.

use std::time::Duration;

use super::group_test_mesh::{real_pair, Pair};
use crate::engine::observed;
use crate::*;

/// The pair's owner presses the button; how the start ended, and whether it still had its
/// reservation then. (It never comes up: a unit test has no audio devices.)
async fn pressed(pair: &Pair) -> (Result<(), String>, bool) {
    let us = &pair.owner;
    let slot = CallSlot::reserve_for(&us.inner, pair.peer_name)
        .await
        .unwrap();
    let started = super::start::start(&us.inner, pair.peer_name, &slot).await;
    (started, slot.release().await)
}

fn count(said: &[String], what: &str) -> usize {
    said.iter().filter(|e| e.contains(what)).count()
}

#[tokio::test]
async fn a_call_the_relay_put_off_rings_when_it_may() {
    let _device = crate::test_device::share().await;
    let pair = real_pair();
    pair.owner.asked.admit_joins();
    pair.owner.asked.refuse_posts(1);
    observed::take();
    let (started, held) = pressed(&pair).await;
    assert!(held);
    // As far as a unit test comes: the audio.
    assert!(started.unwrap_err().contains("audio"));
    let said = observed::take();
    assert!(count(&said, r#""kind":"waiting""#) >= 1, "{said:?}");
    assert_eq!(count(&said, r#""kind":"outgoing""#), 1, "{said:?}");
    let posted = pair.owner.take_posted();
    let offers: Vec<client_core::Envelope> = posted
        .into_iter()
        .filter_map(|e| serde_json::from_value(e).ok())
        .collect();
    // One offer got in, with its whole ring ahead of it.
    let mut left = Vec::new();
    for offer in &offers {
        if let Some(InboundEvent::CallOfferedV2 {
            ring_expires_at, ..
        }) = pair.peer.open(offer).await
        {
            left.push(ring_expires_at.saturating_sub(now_secs()));
        }
    }
    assert_eq!(left.len(), 1);
    assert!(left[0] >= 30, "rings for {} s", left[0]);
}

/// The offer got in, and nobody heard: the call fails here, and their phone is told that it is over
/// instead of ringing for it.
#[tokio::test]
async fn an_offer_that_may_be_in_is_ended_with_the_call() {
    let _device = crate::test_device::share().await;
    let pair = real_pair();
    let us = &pair.owner;
    // (A connection that ends under a post is replaced once.)
    us.asked.mute_posts(2);
    let (started, held) = pressed(&pair).await;
    assert!(started.is_err() && held);
    crate::outbox::drain_call_outbox(&us.inner, &us.client).await;
    let give_up = tokio::time::Instant::now() + Duration::from_secs(20);
    let (mut rang, mut over) = (None, None);
    while over.is_none() {
        assert!(tokio::time::Instant::now() < give_up, "rings on: {rang:?}");
        for envelope in us.take_posted() {
            let envelope = serde_json::from_value(envelope).unwrap();
            match pair.peer.open(&envelope).await {
                Some(InboundEvent::CallOfferedV2 {
                    call_instance_id, ..
                }) => rang = Some(call_instance_id),
                Some(InboundEvent::CallTerminalV2 {
                    call_instance_id, ..
                }) => over = Some(call_instance_id),
                _ => {}
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(rang.is_some());
    assert_eq!(rang, over);
}

/// Hung up while it waits: nothing rings, then or later, and the line is free.
#[tokio::test]
async fn hanging_up_while_the_relay_puts_the_call_off_ends_it() {
    let _device = crate::test_device::share().await;
    let pair = real_pair();
    pair.owner.asked.refuse_posts(1);
    let inner = pair.owner.inner.clone();
    let hang_up = async {
        while pair
            .owner
            .asked
            .refused
            .load(std::sync::atomic::Ordering::SeqCst)
            == 0
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        call_hangup_inner(&inner).await.unwrap();
    };
    let ((started, held), ()) = tokio::join!(pressed(&pair), hang_up);
    assert!(started.is_err() && !held);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(pair.owner.take_posted().is_empty(), "it rang after all");
    assert!(call_slot_free(&*inner.lock().await));
}

#[test]
fn a_busy_relay_is_said_in_words() {
    let refused = client_core::ClientError::Status(429).to_string();
    assert!(super::relay_busy::refused(&refused));
    assert!(!super::relay_busy::in_words(refused).contains("429"));
    let other = client_core::ClientError::Status(500).to_string();
    assert_eq!(super::relay_busy::in_words(other.clone()), other);
}
