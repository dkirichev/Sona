//! A call's signals go round what is queued for a device, and everything queued still opens
//! there: with more waiting than a receiving ratchet keeps keys for, the first of it goes first.

use client_core::callstate::CallTerminalReason;

use super::queue_tests::until;
use super::*;
use crate::cmd::own_order_tests::{linked, Linked};

/// Copies for our linked device, sealed and queued `n` at once, each to sit out some jitter.
async fn copies_wait(t: &Linked, n: usize) {
    let mut s = t.inner.lock().await;
    let sess = &mut *s;
    let alice = sess.account.as_mut().unwrap();
    let me = contact_for("alice", &t.alice_key);
    let copies: Vec<_> = (0..n)
        .flat_map(|_| {
            t.client
                .prepare_typing_fanout(alice, &sess.history, &me, true)
                .unwrap()
        })
        .collect();
    assert_eq!(copies.len(), n);
    sess.history.outbox_push(copies, now_secs() + 6);
    sess.persist().unwrap();
}

/// A call answered here: our linked device is told to stop ringing.
fn answered(t: &Linked, s: &mut Session) {
    ring_terminal_selfsync(
        &t.client,
        s,
        &client_core::callstate::random_call_id(),
        &client_core::callstate::random_call_id(),
        CallTerminalReason::AnsweredElsewhere,
    );
}

/// What reached the linked device, once `n` did: which of it opens, in its order of arrival,
/// and where the call's signal was in that.
async fn at_linked(t: &Linked, n: usize) -> (Vec<bool>, usize) {
    let there = || {
        let posted = t.asked.posted.lock().unwrap();
        let ours = |e: &&serde_json::Value| e["to"].as_str() == Some(t.linked_mailbox.as_str());
        posted.iter().filter(ours).cloned().collect::<Vec<_>>()
    };
    until("everything at the linked device", async || {
        there().len() >= n
    })
    .await;
    let there = there();
    let mut linked = t.linked.lock().await;
    let mut signal = None;
    let mut opened = Vec::new();
    for (at, envelope) in there.iter().enumerate() {
        let frame = serde_json::json!({ "type": "message", "envelope": envelope }).to_string();
        let event = match client_core::decode_frame(&frame, &mut linked) {
            client_core::Decoded::Event { event, .. } => Some(event),
            _ => None,
        };
        opened.push(event.is_some());
        if event.is_some_and(|e| e.is_call_signal()) {
            assert_eq!(signal.replace(at), None, "once");
        }
    }
    (opened, signal.expect("the call's signal is there"))
}

/// Sixty copies wait and a call is answered: the first of them go before the signal, and the
/// linked device opens them all. (How many go first is `sealorder`'s to test.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_signal_leaves_everything_queued_openable() {
    let t = linked();
    copies_wait(&t, 60).await;
    answered(&t, &mut *t.inner.lock().await);
    drain_call_outbox(&t.inner, &t.client).await;
    let (opened, signal) = at_linked(&t, 61).await;
    let lost = opened.iter().filter(|o| !**o).count();
    assert_eq!(lost, 0, "of 61, with the signal at {signal}");
    assert!(signal > 0);
}

/// Twenty wait: it goes round them all.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_signal_does_not_wait_for_a_short_queue() {
    let t = linked();
    copies_wait(&t, 20).await;
    answered(&t, &mut *t.inner.lock().await);
    drain_call_outbox(&t.inner, &t.client).await;
    spawn_outbox_drain(t.inner.clone(), t.client.clone(), 0);
    let (opened, signal) = at_linked(&t, 21).await;
    assert!(opened.iter().all(|o| *o), "{opened:?}");
    assert_eq!(signal, 0);
}

/// A sticker is held back for its size, first in the line, and a call is answered. The signal
/// goes round it while it may; with more behind the sticker than the device can be passed over
/// for, the sticker is not held back any longer, and everything opens.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_signal_does_not_wait_for_a_sticker_that_is_held_back() {
    for behind_it in [5, 60] {
        let t = linked();
        t.keep_routes();
        crate::large_posts::nothing_left(&t.client);
        {
            let mut s = t.inner.lock().await;
            let sess = &mut *s;
            let picture = Arc::new(client_core::sticker::Sticker {
                w: 100,
                h: 100,
                webp: vec![7; client_core::sticker::MADE_BYTES],
            });
            let me = t.client.fetch_routes(&[], "alice", Reuse::IfUnchanged);
            let me = me.await.unwrap();
            let (sticker, at) = (picture.reference(), now_secs());
            let history = &mut sess.history;
            history.record_sticker_note("a sticker", sticker, at, None);
            history.tell_of_note("a sticker");
            let account = sess.account.as_mut().unwrap();
            let sealed = t.client.seal_notes(&me, account, history, |mut m| {
                m.picture = Some(picture.clone());
                m
            });
            sealed.unwrap();
            assert_eq!(history.outbox_len(), 1);
        }
        copies_wait(&t, behind_it).await;
        spawn_outbox_drain(t.inner.clone(), t.client.clone(), 0);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(t.asked.posted.lock().unwrap().is_empty(), "held back");
        answered(&t, &mut *t.inner.lock().await);
        drain_call_outbox(&t.inner, &t.client).await;
        if behind_it == 5 {
            let (opened, signal) = at_linked(&t, 1).await;
            assert_eq!((opened, signal), (vec![true], 0));
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert_eq!(t.inner.lock().await.history.outbox_len(), 6);
        } else {
            let (opened, signal) = at_linked(&t, 62).await;
            let lost = opened.iter().filter(|o| !**o).count();
            assert_eq!(lost, 0, "of 62, with the signal at {signal}");
            assert!(signal > 0);
        }
    }
}

/// The vault locks on a call with sixty waiting: its end goes out with them, and all of it opens.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lock_during_a_call_leaves_everything_queued_openable() {
    let t = linked();
    copies_wait(&t, 60).await;
    {
        let mut s = t.inner.lock().await;
        answered(&t, &mut s);
        crate::outbox::hand_over_at_lock(&t.inner, &mut s);
        crate::chat_outbox::hand_over_at_lock(&t.inner, &mut s);
        s.history = History::new();
        s.account = None;
    }
    let (opened, signal) = at_linked(&t, 61).await;
    let lost = opened.iter().filter(|o| !**o).count();
    assert_eq!(lost, 0, "of 61, with the signal at {signal}");
}

/// A queue that does not move does not keep a phone from ringing for ever.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_signal_does_not_wait_for_a_queue_that_is_stuck() {
    let t = linked();
    copies_wait(&t, 60).await;
    answered(&t, &mut *t.inner.lock().await);
    let signal = t.inner.lock().await.history.call_outbox_due(now_secs());
    t.asked.hold_posts();
    may_pass(&t.inner, &t.client, &signal[0]).await;
    assert_eq!(t.inner.lock().await.history.outbox_len(), 60);
    t.asked.let_posts_in();
}

/// Answered here and hung up again before the caller has said whose the call is: our linked
/// device, which still rings, is told that it is over.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hang_up_right_after_the_answer_stops_the_ring_on_our_other_device() {
    let t = linked();
    let call = client_core::callstate::random_call_id();
    let offer_id = client_core::callstate::random_call_id();
    t.inner.lock().await.claiming = Some(PendingClaim {
        offer: PendingOffer {
            call_instance_id: call.clone(),
            offer_id: offer_id.clone(),
            ring_handle: client_core::callstate::random_call_id(),
            call_id: client_core::callstate::random_call_id(),
            key_b64: String::new(),
            username: "bob".into(),
            peer_key: t.bob_key.clone(),
            caller_device_id: client_core::PRIMARY_DEVICE_ID.into(),
            caller_reply_to_mailbox: "b".repeat(64),
            expires_at: now_secs() + 40,
            caps: Vec::new(),
        },
        claim_nonce: "n".into(),
        answering_device_id: client_core::PRIMARY_DEVICE_ID.into(),
    });
    call_hangup_inner(&t.inner).await.unwrap();
    drain_call_outbox(&t.inner, &t.client).await;
    let ours = |t: &Linked| {
        let posted = t.asked.posted.lock().unwrap();
        let to = |e: &&serde_json::Value| e["to"].as_str() == Some(t.linked_mailbox.as_str());
        posted.iter().filter(to).cloned().collect::<Vec<_>>()
    };
    until("a word for the linked device", async || {
        !ours(&t).is_empty()
    })
    .await;
    let mut linked = t.linked.lock().await;
    let said = ours(&t).into_iter().find_map(|envelope| {
        let frame = serde_json::json!({ "type": "message", "envelope": envelope }).to_string();
        match client_core::decode_frame(&frame, &mut linked) {
            client_core::Decoded::Event { event, .. } => match event {
                InboundEvent::SelfCallTerminalV2 {
                    call_instance_id,
                    offer_id,
                    reason,
                    ..
                } => Some((call_instance_id, offer_id, reason)),
                _ => None,
            },
            _ => None,
        }
    });
    assert_eq!(
        said,
        Some((call, offer_id, CallTerminalReason::DeclinedElsewhere))
    );
}
