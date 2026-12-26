//! A group's ring answered while the disk is full, or the relay takes nothing (`group_answer`).

use std::sync::atomic::Ordering::SeqCst;
use std::time::Duration;

use super::group_world::*;
use super::relay_busy_tests::disk_full;
use crate::engine::observed;
use crate::outbox::{drain_call_outbox, queued_controls};
use crate::*;

const SOON: Duration = Duration::from_secs(20);

/// 0 calls the group and 1 rings, under this handle.
async fn ringing(world: &World) -> String {
    world.call(0).await.unwrap().unwrap();
    world
        .until("it rings", SOON, || async {
            world.rings(1).await.is_some()
        })
        .await;
    let s = world.inner(1).lock().await;
    s.group_incoming.as_ref().unwrap().ring_handle.clone()
}

/// Who starts a call of the group, and who answers it, waits for a word of the others: a delivery
/// socket that died with the network is not given its ordinary time meanwhile (`delivery_beside`).
#[tokio::test]
async fn a_start_and_an_answer_ask_the_socket_for_a_sign_of_life() {
    let world = world(3, None).await;
    let begun = tokio::time::Instant::now();
    ringing(&world).await;
    assert!(world.inner(0).lock().await.word.since(begun), "the start");
    // (The ring has asked already, for its own end.)
    let pressed = tokio::time::Instant::now();
    world.answer(1).await;
    assert!(
        world.inner(1).lock().await.word.since(pressed),
        "the answer"
    );
    world.together(&[0, 1]).await;
}

/// An answer that cannot be written down does not go out, then or later: the starter would name
/// the winner of a call this device is not in. Its user hears why.
#[tokio::test]
async fn an_answer_the_disk_refuses_is_over() {
    let world = world(3, None).await;
    let ring = ringing(&world).await;
    let answers = &world.mesh.nodes[1].dev;
    let full = disk_full(answers).await;
    observed::take();
    world.answer(1).await;
    let said = observed::take();
    let told = |e: &String| e.contains("ended") && e.contains(crate::outbox::NOT_SAVED);
    assert!(said.iter().any(told), "{said:?}");
    std::fs::remove_dir(&full).unwrap();
    {
        let s = answers.inner.lock().await;
        assert!(call_slot_free(&s) && queued_controls(&s).is_empty());
        assert!(!eng().system_calls().contains(&ring));
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let s = world.inner(0).lock().await;
    let call = s.group_call.as_ref().expect("still rings the others");
    assert!(call.answer_arbiters.is_empty(), "answered after all");
    drop(s);
    // The call runs on, and its button gets into it.
    world.call(1).await.unwrap().unwrap();
    world.together(&[0, 1]).await;
}

/// The relay puts the answer off for longer than a starter is given to name the winner: the page
/// is told how long, the answer is not given up meanwhile, and it gets in once it is taken.
#[tokio::test]
async fn an_answer_the_relay_puts_off_waits_and_says_so() {
    let world = world(3, None).await;
    ringing(&world).await;
    let answers = &world.mesh.nodes[1].dev;
    // (The world hands a queued control over by itself; this one is the relay's to take.)
    world.mails_by_relay(1);
    answers.asked.refuse_posts(usize::MAX);
    world.answer(1).await;
    let (call, nonce, until, claim) = {
        let s = answers.inner.lock().await;
        let claiming = s.group_claiming.as_ref().unwrap();
        let (call, nonce) = (&claiming.offer.call_instance, &claiming.claim_nonce);
        let until = claiming.offer.deadline.expires_at;
        (call.clone(), nonce.clone(), until, queued_controls(&s))
    };
    assert_eq!(claim.len(), 1);
    drain_call_outbox(&answers.inner, &answers.client).await;
    // (What the app waits with, once more, for what it tells the page is recorded by thread.)
    observed::take();
    let waits = super::group_answer::taken(&answers.inner, &call, &nonce, &claim, until);
    let longer = super::group_fallback::WAIT + Duration::from_secs(2);
    let ended = tokio::time::timeout(longer, waits).await;
    assert!(ended.is_err(), "not waited for: {ended:?}");
    let said = observed::take();
    let told = |e: &String| {
        let waiting = [r#""kind":"waiting""#, r#""what":"connect""#];
        waiting.iter().all(|w| e.contains(w)) && !e.contains(r#""secs":0"#)
    };
    assert!(said.iter().any(told), "{said:?}");
    assert!(answers.asked.refused.load(SeqCst) > 0);
    let s = world.inner(1).lock().await;
    assert!(s.group_claiming.is_some(), "given up meanwhile");
    drop(s);
    answers.asked.refuse_posts(0);
    world.together(&[0, 1]).await;
}

/// The same for the offers of an answer that has won.
#[tokio::test]
async fn so_do_the_offers_of_a_won_answer() {
    let world = world(3, None).await;
    ringing(&world).await;
    let answers = &world.mesh.nodes[1].dev;
    answers.asked.refuse_posts(usize::MAX);
    world.answer(1).await;
    world
        .until("its offers are turned down", SOON, || async {
            answers.asked.refused.load(SeqCst) > 0
        })
        .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let s = world.inner(1).lock().await;
    assert!(s.group_claiming.is_some(), "the answer failed");
    drop(s);
    answers.asked.refuse_posts(0);
    world.together(&[0, 1]).await;
}
