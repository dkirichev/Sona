//! A call whose caller's process ended, at both ends: it is called off by the next one, and it does
//! not keep the other end busy for the same device's next call.

use std::time::Duration;

use client_core::callstate::{random_call_id, CallTerminalReason, CALL_RING_TIMEOUT_SECS};
use client_core::callstore::CallStore;
use client_core::keptring::KeptRing;

use super::group_test_mesh::{real_pair, Device, Pair};
use super::ring_out_tests::{chips, deliver_controls, place_call};
use crate::*;

const MISSED: [&str; 1] = ["📞 Missed call"];
const UNANSWERED: [&str; 1] = ["📞 Unanswered call"];

/// The process ends, and the next one opens the vault.
async fn restart(device: &Device) {
    let mut s = device.inner.lock().await;
    s.call = None;
    s.outgoing_setup = None;
    s.dialing = None;
    s.call_store = CallStore::default();
    load_call_store(&mut s);
}

async fn on_disk(device: &Device) -> CallStore {
    let s = device.inner.lock().await;
    let blob = std::fs::read(s.call_store_path()).expect("the store is written");
    let key = crypto_core::callkey::call_store_key(&[9; crypto_core::DEVICE_KEY_LEN]);
    CallStore::open(&key, &blob).expect("and opens")
}

/// The owner calls and the peer rings: `s.call` there, `s.incoming` here.
async fn rung(pair: &Pair, ring_left: u64) {
    let (offer, _, _) = place_call(pair, ring_left).await;
    let event = pair.peer.open(&offer).await.expect("the offer opens");
    handle_call_signal(&pair.peer.inner, &pair.peer.client, event).await;
}

/// The call the owner has, or the peer rings for.
async fn call_of(device: &Device) -> Option<String> {
    let s = device.inner.lock().await;
    let rings = s.incoming.as_ref().map(|o| o.call_instance_id.clone());
    rings.or(s.call.as_ref().map(|c| c.call_instance_id.clone()))
}

/// As the start of a call leaves it on the disk.
async fn written_down(caller: &Device, callee: (&Device, &str)) {
    let mut s = caller.inner.lock().await;
    let call = s.call.as_ref().expect("a call");
    let ring = KeptRing {
        call_instance_id: call.call_instance_id.clone(),
        offer_id: call.offer_id.clone(),
        ring_handle: random_call_id(),
        convo: callee.0.key.clone(),
        group: false,
        from: callee.1.into(),
        name: callee.1.into(),
        rang_at: now_secs(),
        ring_expires_at: now_secs() + CALL_RING_TIMEOUT_SECS,
        starter: None,
    };
    super::placed::rings(&mut s, ring);
    crate::call::store::save_call_store(&s);
}

/// The process ends once the offers are out: the next one calls the call off, once, and their phone
/// stops ringing.
#[tokio::test]
async fn a_call_whose_process_ended_is_called_off_by_the_next() {
    let _device = crate::test_device::share().await;
    let pair = real_pair();
    let us = &pair.owner;
    load_call_store(&mut *us.inner.lock().await);
    crate::engine::observed::take();
    let slot = CallSlot::reserve_for(&us.inner, pair.peer_name)
        .await
        .unwrap();
    let (inner, name) = (us.inner.clone(), pair.peer_name);
    let start = tokio::spawn(async move {
        let _ = super::start::start(&inner, name, &slot).await;
        // (No audio in a unit test, so it gives up; the call here goes on ringing.)
        std::future::pending::<()>().await
    });
    let give_up = tokio::time::Instant::now() + Duration::from_secs(20);
    let out = r#""kind":"outgoing""#;
    while !(crate::engine::observed::take().iter()).any(|e| e.contains(out)) {
        assert!(tokio::time::Instant::now() < give_up, "no offer went out");
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    start.abort();
    let _ = start.await;
    let call = on_disk(us).await.placed.expect("named while it rings");
    // It rings there.
    let mut offer = None;
    while offer.is_none() {
        assert!(tokio::time::Instant::now() < give_up, "the offer is lost");
        for envelope in us.take_posted() {
            let envelope = serde_json::from_value(envelope).unwrap();
            offer = pair.peer.open(&envelope).await;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let them = &pair.peer;
    handle_call_signal(&them.inner, &them.client, offer.unwrap()).await;
    assert_eq!(call_of(them).await, Some(call.call_instance_id));

    // A start in front of the locked vault has no account to say it with, and leaves it there.
    let account = us.inner.lock().await.account.take();
    restart(us).await;
    assert!(on_disk(us).await.placed.is_some(), "forgotten");
    us.inner.lock().await.account = account;
    restart(us).await;
    let said = deliver_controls(us, them).await;
    assert_eq!(said, [CallTerminalReason::CallerCancelled]);
    assert_eq!(call_of(them).await, None, "rings on");
    assert_eq!(chips(them, us).await, MISSED);
    assert_eq!(chips(us, them).await, UNANSWERED);
    assert!(on_disk(us).await.placed.is_none());
    restart(us).await;
    assert_eq!(chips(us, them).await, UNANSWERED, "written down again");
}

/// Answered, or hung up: not one for the next process to call off.
#[tokio::test]
async fn a_call_that_is_no_longer_ringing_is_not_called_off() {
    let _device = crate::test_device::share().await;
    let pair = real_pair();
    let us = &pair.owner;
    load_call_store(&mut *us.inner.lock().await);
    rung(&pair, CALL_RING_TIMEOUT_SECS).await;
    written_down(us, (&pair.peer, pair.peer_name)).await;
    assert!(on_disk(us).await.placed.is_some());
    call_hangup_inner(&us.inner).await.unwrap();
    assert!(on_disk(us).await.placed.is_none(), "hung up");
    let lines = chips(us, &pair.peer).await;
    restart(us).await;
    assert_eq!(chips(us, &pair.peer).await, lines);
    deliver_controls(us, &pair.peer).await;

    rung(&pair, CALL_RING_TIMEOUT_SECS).await;
    written_down(us, (&pair.peer, pair.peer_name)).await;
    call_accept_inner(&pair.peer.inner).await.unwrap();
    deliver_controls(&pair.peer, us).await;
    {
        let s = us.inner.lock().await;
        assert!(!super::placed::unanswered(&s), "taken");
        crate::call::store::save_call_store(&s);
    }
    assert!(on_disk(us).await.placed.is_none(), "answered");
}

/// The caller's process ended without a word, and the same device calls again: the new call rings,
/// and the old one was missed.
#[tokio::test]
async fn a_device_that_calls_again_has_given_its_older_call_up() {
    let _device = crate::test_device::share().await;
    for answered in [false, true] {
        let pair = real_pair();
        let (us, them) = (&pair.owner, &pair.peer);
        rung(&pair, CALL_RING_TIMEOUT_SECS).await;
        let old = call_of(them).await.expect("rings");
        if answered {
            call_accept_inner(&them.inner).await.unwrap();
        }
        us.inner.lock().await.call = None;
        rung(&pair, CALL_RING_TIMEOUT_SECS).await;
        let new = call_of(them).await.expect("rings again");
        assert_ne!(new, old);
        assert_eq!(call_of(us).await, Some(new));
        let s = them.inner.lock().await;
        assert!(s.claiming.is_none() && s.busy_rings.is_empty());
        assert!(s.call_store.registry.terminal_reason(&old).is_some());
        drop(s);
        let line = chips(them, us).await;
        let expected = if answered {
            "📞 Call ended"
        } else {
            MISSED[0]
        };
        assert_eq!(line, [expected]);
    }
}

/// A call as it stands at `them`, in which `pair.owner`'s device was heard `ago` seconds ago.
fn talked(pair: &Pair, ago: u64) -> CallCtl {
    let mut call = super::system::tests::a_call(&random_call_id(), "old-room");
    call.call_instance_id = random_call_id();
    call.offer_id = random_call_id();
    call.peer_key = pair.owner.key.clone();
    call.peer_device_key = pair.owner.key.clone();
    call.connected
        .store(true, std::sync::atomic::Ordering::Relaxed);
    call.clock = CallClock::connected_for(ago);
    call
}

/// So has one we were talking to, whether the drop was noticed here or not: it does not come back
/// to that call.
#[tokio::test]
async fn a_device_that_calls_again_does_not_come_back_to_the_call_they_were_in() {
    let _device = crate::test_device::share().await;
    for noticed in [true, false] {
        let pair = real_pair();
        let them = &pair.peer;
        let old = talked(&pair, 30);
        let was = old.call_instance_id.clone();
        {
            let mut s = them.inner.lock().await;
            if noticed {
                s.reconnect = Some(PendingReconnect::of(&old));
            } else {
                s.call = Some(old);
            }
        }
        rung(&pair, CALL_RING_TIMEOUT_SECS).await;
        let s = them.inner.lock().await;
        assert!(s.reconnect.is_none() && s.call.is_none(), "{noticed}");
        let rings = s.incoming.as_ref().expect("told busy");
        assert_ne!(rings.call_instance_id, was);
    }
}

/// Both called at once, one call was kept, and the offer of the other comes when that is up: it
/// was made before anybody was heard, and ends nothing.
#[tokio::test]
async fn an_offer_from_before_they_were_heard_does_not_end_the_call() {
    let _device = crate::test_device::share().await;
    let pair = real_pair();
    let them = &pair.peer;
    let kept = talked(&pair, 1);
    let is = kept.call_instance_id.clone();
    them.inner.lock().await.call = Some(kept);
    let (late, _, _) = place_call(&pair, CALL_RING_TIMEOUT_SECS - 5).await;
    let event = them.open(&late).await.expect("the offer opens");
    handle_call_signal(&them.inner, &them.client, event).await;
    assert_eq!(call_of(them).await, Some(is));
}

/// An offer from before, which the relay had kept back, is not a new call; nor is somebody else's.
#[tokio::test]
async fn a_late_offer_does_not_take_the_place_of_the_call_that_rings() {
    let _device = crate::test_device::share().await;
    let pair = real_pair();
    let (late, _, _) = place_call(&pair, CALL_RING_TIMEOUT_SECS - 20).await;
    rung(&pair, CALL_RING_TIMEOUT_SECS).await;
    let them = &pair.peer;
    let rings = call_of(them).await.expect("rings");
    let event = them.open(&late).await.expect("the offer opens");
    handle_call_signal(&them.inner, &them.client, event).await;
    assert_eq!(call_of(them).await, Some(rings.clone()));
    let mut s = them.inner.lock().await;
    let (now, later) = (now_secs(), now_secs() + 600);
    super::placed::older_is_over(&mut s, "somebody else", now, later);
    assert!(s.incoming.is_some());
}
